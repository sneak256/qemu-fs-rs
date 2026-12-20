// SPDX-License-Identifier: GPL-2.0-or-later
//! NTFS driver: read and write.
//!
//! Reads boot sector, MFT records with update-sequence fixups, attributes,
//! runlists, resident/non-resident and sparse streams, LZNT1 compressed
//! streams, alternate data streams, EAs, reparse points and directory
//! B+ trees.  The write path maintains MFT records, `$MFTMirr`, runlists,
//! `$Bitmap`, directory indexes, hard links, symbolic links, sparse
//! truncation, streams, EAs and timestamps.  EFS encryption and writing
//! compressed streams are deliberately refused.

use crate::io::*;
use std::sync::Arc;

const ATTR_STANDARD_INFO: u32 = 0x10;
const ATTR_FILE_NAME: u32 = 0x30;
const ATTR_DATA: u32 = 0x80;
const ATTR_INDEX_ROOT: u32 = 0x90;
const ATTR_INDEX_ALLOCATION: u32 = 0xa0;
const ATTR_REPARSE: u32 = 0xc0;
const ATTR_EA_INFO: u32 = 0xd0;
const ATTR_EA: u32 = 0xe0;
const ATTR_END: u32 = 0xffff_ffff;

const FILE_ATTR_DIRECTORY: u32 = 0x10;
const FILE_ATTR_ARCHIVE: u32 = 0x20;
const FILE_ATTR_SPARSE: u32 = 0x200;
const FILE_ATTR_REPARSE: u32 = 0x400;

const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;
const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;

const FLAG_COMPRESSED: u16 = 0x0001;
const FLAG_ENCRYPTED: u16 = 0x4000;

pub struct Ntfs {
    dev: Arc<dyn BlockDevice>,
    pub bytes_per_sector: u32,
    pub sectors_per_cluster: u32,
    pub cluster_size: u32,
    pub total_sectors: u64,
    pub serial: u64,
    pub mft_lcn: u64,
    mftmirr_lcn: u64,
    pub mft_record_size: u32,
    pub index_block_size: u32,
    pub volume_label: String,
    mft_runs: Vec<(u64, u64)>, // (lcn, cluster count)
    upcase: Vec<u16>,
}

#[derive(Clone)]
pub struct Attr {
    pub kind: u32,
    pub name: String,
    pub flags: u16,
    pub non_resident: bool,
    pub value: Vec<u8>,
    pub runs: Vec<(u64, u64)>,
    pub real_size: u64,
    pub allocated_size: u64,
    /// compression unit as a power of two clusters (only for compressed streams)
    pub comp_unit: u16,
}

#[derive(Clone)]
pub struct Record {
    pub number: u64,
    pub is_dir: bool,
    pub attrs: Vec<Attr>,
}

#[derive(Clone)]
pub struct DirItem {
    pub name: String,
    pub mft_ref: u64,
    pub is_dir: bool,
    pub size: u64,
}

pub struct Meta {
    pub is_dir: bool,
    pub size: u64,
    pub mtime: u32,
    pub ctime: u32,
    pub mft_ref: u64,
    pub nlink: u32,
    pub is_symlink: bool,
    pub link_target: Option<String>,
}

fn filetime_to_unix(ft: u64) -> u32 {
    // 100ns intervals since 1601-01-01
    if ft < 116_444_736_000_000_000 {
        return 0;
    }
    let secs = (ft - 116_444_736_000_000_000) / 10_000_000;
    secs.min(u32::MAX as u64) as u32
}

fn utf16_name(b: &[u8]) -> String {
    let mut units = Vec::with_capacity(b.len() / 2);
    for c in b.chunks_exact(2) {
        let u = u16::from_le_bytes([c[0], c[1]]);
        if u == 0 {
            break;
        }
        units.push(u);
    }
    String::from_utf16_lossy(&units)
}

fn default_upcase_table() -> Vec<u16> {
    (0..=0xffffu32)
        .map(|u| {
            if (0x61..=0x7a).contains(&u) {
                (u - 0x20) as u16
            } else {
                u as u16
            }
        })
        .collect()
}

fn index_name_units(key: &[u8]) -> Option<Vec<u16>> {
    if key.len() < 66 {
        return None;
    }
    let nl = key[64] as usize;
    if 66 + nl * 2 > key.len() {
        return None;
    }
    Some(
        key[66..66 + nl * 2]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect(),
    )
}

/// NTFS `$I30` collation: compare UTF-16 code units 1:1 through the volume's
/// `$UpCase` table, then (for case-only ties) raw UTF-16 code units, matching
/// ntfs-3g's `ntfs_file_values_compare`.
fn compare_index_keys_with_upcase(upcase: &[u16], a: &[u8], b: &[u8]) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let up = |u: u16| upcase.get(u as usize).copied().unwrap_or(u);
    let ua = index_name_units(a).unwrap_or_default();
    let ub = index_name_units(b).unwrap_or_default();
    let n = ua.len().min(ub.len());
    for i in 0..n {
        match up(ua[i]).cmp(&up(ub[i])) {
            Ordering::Equal => {}
            ord => return ord,
        }
    }
    match ua.len().cmp(&ub.len()) {
        Ordering::Equal => {}
        ord => return ord,
    }
    for i in 0..n {
        match ua[i].cmp(&ub[i]) {
            Ordering::Equal => {}
            ord => return ord,
        }
    }
    match a.get(65).cmp(&b.get(65)) {
        Ordering::Equal => a.cmp(b),
        ord => ord,
    }
}

fn parse_runlist(b: &[u8]) -> Vec<(u64, u64)> {
    let mut runs = Vec::new();
    let mut pos = 0usize;
    let mut lcn: i64 = 0;
    while pos < b.len() {
        let h = b[pos];
        if h == 0 {
            break;
        }
        let len_bytes = (h & 0x0f) as usize;
        let off_bytes = (h >> 4) as usize;
        if len_bytes == 0 || pos + 1 + len_bytes + off_bytes > b.len() {
            break;
        }
        let mut length = 0u64;
        for i in 0..len_bytes {
            length |= (b[pos + 1 + i] as u64) << (8 * i);
        }
        let mut delta = 0i64;
        if off_bytes > 0 {
            let mut raw = 0i64;
            for i in 0..off_bytes {
                raw |= (b[pos + 1 + len_bytes + i] as i64) << (8 * i);
            }
            // sign extend
            let shift = 64 - 8 * off_bytes as u32;
            delta = (raw << shift) >> shift;
        }
        if off_bytes == 0 {
            runs.push((u64::MAX, length)); // sparse
        } else {
            lcn += delta;
            if lcn < 0 {
                break;
            }
            runs.push((lcn as u64, length));
        }
        pos += 1 + len_bytes + off_bytes;
    }
    runs
}

impl Ntfs {
    pub fn open(dev: Arc<dyn BlockDevice>) -> Result<Ntfs> {
        let b = read_vec(&*dev, 0, 512)?;
        if &b[3..11] != b"NTFS    " {
            return Err(Error::new("ntfs: bad OEM id"));
        }
        let bytes_per_sector = rd_le16(&b, 11) as u32;
        let sectors_per_cluster = b[13] as u32;
        let total_sectors = rd_le64(&b, 0x28);
        let mft_lcn = rd_le64(&b, 0x30);
        let mftmirr_lcn = rd_le64(&b, 0x38);
        let clusters_per_record = b[0x40] as i8;
        let clusters_per_index = b[0x41] as i8;
        let serial = rd_le64(&b, 0x48);
        if bytes_per_sector < 512 || !bytes_per_sector.is_power_of_two() {
            return Err(Error::new("ntfs: bad sector size"));
        }
        if sectors_per_cluster == 0 || !sectors_per_cluster.is_power_of_two() {
            return Err(Error::new("ntfs: bad cluster size"));
        }
        let cluster_size = bytes_per_sector * sectors_per_cluster;
        let record_size = if clusters_per_record < 0 {
            1u32 << (-clusters_per_record as u32)
        } else {
            cluster_size * clusters_per_record as u32
        };
        let index_block = if clusters_per_index < 0 {
            1u32 << (-clusters_per_index as u32)
        } else if clusters_per_index == 0 {
            // mkntfs leaves this as 0 when one cluster is used per index buffer
            cluster_size
        } else {
            cluster_size * clusters_per_index as u32
        };
        if record_size < 512 || record_size > 65536 {
            return Err(Error::new("ntfs: bad MFT record size"));
        }
        let mut fs = Ntfs {
            dev,
            bytes_per_sector,
            sectors_per_cluster,
            cluster_size,
            total_sectors,
            serial,
            mft_lcn,
            mftmirr_lcn,
            mft_record_size: record_size,
            index_block_size: index_block,
            volume_label: String::new(),
            mft_runs: vec![(mft_lcn, 0)],
            upcase: default_upcase_table(),
        };
        // Bootstrap $MFT from record 0 (assume the first record is contiguous),
        // then replace the mapping with $MFT's own $DATA runlist.
        fs.mft_runs = vec![(mft_lcn, 1 << 20)];
        if let Ok(rec0) = fs.record(0) {
            for a in &rec0.attrs {
                if a.kind == ATTR_DATA && a.non_resident && a.name.is_empty() {
                    if !a.runs.is_empty() {
                        fs.mft_runs = a.runs.clone();
                    }
                }
            }
        }
        if let Ok(rec) = fs.record(3) {
            for a in &rec.attrs {
                if a.kind == ATTR_DATA && !a.non_resident && a.name.is_empty() {
                    fs.volume_label = utf16_name(&a.value);
                }
            }
        }
        // $UpCase (MFT record 10): 65536 little-endian u16 entries mapping each
        // UTF-16 code unit 1:1. NTFS collation compares these code units, not
        // Rust Unicode scalar values or multi-character uppercase expansions.
        if let Ok(rec) = fs.record(10) {
            if let Some(a) = rec.attrs.iter().find(|a| a.kind == ATTR_DATA && a.name.is_empty()) {
                if let Ok(data) = fs.read_stream(a) {
                    let n = (data.len() / 2).min(65536);
                    if n > 0 {
                        let mut table = default_upcase_table();
                        for i in 0..n {
                            table[i] = u16::from_le_bytes([data[i * 2], data[i * 2 + 1]]);
                        }
                        fs.upcase = table;
                    }
                }
            }
        }
        // The authoritative index block size for directories is in the root
        // directory's $INDEX_ROOT. On volumes whose cluster is 64 KiB mkntfs
        // leaves the boot byte as 0 while $INDEX_ROOT says 4096 bytes.
        if let Ok(root) = fs.record(5) {
            let bs = fs.effective_index_block_size(&root);
            let bps = fs.bytes_per_sector as usize;
            if bs >= bps && bs.is_power_of_two() && bs % bps == 0 {
                fs.index_block_size = bs as u32;
            }
        }
        Ok(fs)
    }

    fn upcase_unit(&self, u: u16) -> u16 {
        self.upcase.get(u as usize).copied().unwrap_or(u)
    }

    fn names_equal(&self, a: &str, b: &str) -> bool {
        let mut ia = a.encode_utf16();
        let mut ib = b.encode_utf16();
        loop {
            match (ia.next(), ib.next()) {
                (Some(x), Some(y)) if self.upcase_unit(x) == self.upcase_unit(y) => {}
                (None, None) => return true,
                _ => return false,
            }
        }
    }

    fn lcn_to_offset(&self, lcn: u64) -> u64 {
        lcn * self.cluster_size as u64
    }

    fn mft_record_offset(&self, number: u64) -> u64 {
        let byte = number * self.mft_record_size as u64;
        let cluster_bytes = self.cluster_size as u64;
        let cluster_index = byte / cluster_bytes;
        let in_cluster = byte % cluster_bytes;
        // walk the runs to find the cluster
        let mut remaining = cluster_index;
        for (lcn, count) in &self.mft_runs {
            if *lcn == u64::MAX {
                if remaining < *count {
                    return 0; // sparse hole -> zeros
                }
                remaining -= *count;
                continue;
            }
            if remaining < *count {
                return (*lcn + remaining) * cluster_bytes + in_cluster;
            }
            remaining -= *count;
        }
        0
    }

    pub fn read_mft_bytes(&self, number: u64) -> Result<Vec<u8>> {
        let off = self.mft_record_offset(number);
        if off == 0 {
            return Err(Error::new(format!("ntfs: MFT record {number} is sparse")));
        }
        let mut raw = read_vec(&*self.dev, off, self.mft_record_size as usize)?;
        // undo the update sequence array: leave the caller with the real bytes,
        // otherwise every write-back would persist the USN into user data
        if raw.len() >= 8 && &raw[0..4] == b"FILE" {
            let usa_off = rd_le16(&raw, 4) as usize;
            let usa_cnt = rd_le16(&raw, 6) as usize;
            let block = self.bytes_per_sector as usize;
            if usa_cnt > 0 && usa_off + usa_cnt * 2 <= raw.len() {
                for i in 1..usa_cnt {
                    let end = i * block;
                    if end > raw.len() {
                        break;
                    }
                    raw[end - 2] = raw[usa_off + i * 2];
                    raw[end - 1] = raw[usa_off + i * 2 + 1];
                }
            }
        }
        Ok(raw)
    }

    pub fn record(&self, number: u64) -> Result<Record> {
        let mut raw = self.read_mft_bytes(number)?;
        if &raw[0..4] != b"FILE" {
            return Err(Error::new(format!("ntfs: bad FILE record {number}")));
        }
        // apply update sequence array
        let usa_off = rd_le16(&raw, 4) as usize;
        let usa_cnt = rd_le16(&raw, 6) as usize;
        if usa_cnt > 0 && usa_off + usa_cnt * 2 <= raw.len() {
            let usn = [raw[usa_off], raw[usa_off + 1]];
            let block = self.bytes_per_sector as usize;
            for i in 1..usa_cnt {
                let end = i * block;
                if end > raw.len() {
                    break;
                }
                let s = raw[end - 2];
                let t = raw[end - 1];
                let _ = (s, t);
                raw[end - 2] = raw[usa_off + i * 2];
                raw[end - 1] = raw[usa_off + i * 2 + 1];
            }
            let _ = usn;
        }
        let attrs_off = rd_le16(&raw, 20) as usize;
        let flags = rd_le16(&raw, 22);
        let used = (rd_le32(&raw, 24) as usize).min(raw.len());
        let mut attrs = Vec::new();
        let mut pos = attrs_off;
        while pos + 8 <= used {
            let kind = rd_le32(&raw, pos);
            if kind == ATTR_END {
                break;
            }
            let length = rd_le32(&raw, pos + 4) as usize;
            if length < 16 || pos + length > raw.len() {
                break;
            }
            let a = &raw[pos..pos + length];
            // resident header is 24 bytes, the non-resident one 64; anything
            // shorter is a malformed record and must not be indexed into
            let hdr = if a.get(8).copied().unwrap_or(0) != 0 { 64 } else { 24 };
            if a.len() < hdr {
                pos += 8;
                continue;
            }
            let non_resident = a[8] != 0;
            let name_len = a[9] as usize;
            let name_off = rd_le16(a, 10) as usize;
            let aflags = rd_le16(a, 12);
            let name = if name_len > 0 && name_off + name_len * 2 <= a.len() {
                utf16_name(&a[name_off..name_off + name_len * 2])
            } else {
                String::new()
            };
            let mut attr = Attr {
                kind,
                name,
                flags: aflags,
                non_resident,
                value: Vec::new(),
                runs: Vec::new(),
                real_size: 0,
                allocated_size: 0,
                comp_unit: 0,
            };
            if non_resident {
                let lowest = rd_le64(a, 16);
                let _ = lowest;
                let run_off = rd_le16(a, 32) as usize;
                // clamp to the volume: a forged size must not drive allocation
                let vol = self.total_sectors.saturating_mul(self.bytes_per_sector as u64);
                attr.real_size = rd_le64(a, 48).min(vol);
                attr.allocated_size = rd_le64(a, 40).min(vol).max(attr.real_size);
                attr.comp_unit = rd_le16(a, 34);
                if run_off < a.len() {
                    attr.runs = parse_runlist(&a[run_off..]);
                }
            } else {
                let vlen = rd_le32(a, 16) as usize;
                let voff = rd_le16(a, 20) as usize;
                if voff + vlen <= a.len() {
                    attr.value = a[voff..voff + vlen].to_vec();
                }
                attr.real_size = (vlen as u64).min(a.len() as u64);
                attr.allocated_size = attr.real_size;
            }
            attrs.push(attr);
            pos += length;
            pos = (pos + 7) & !7usize;
        }
        Ok(Record {
            number,
            is_dir: flags & 0x2 != 0,
            attrs,
        })
    }

    fn cluster_at(&self, a: &Attr, vcn: u64) -> Option<u64> {
        let mut base = 0u64;
        for (lcn, count) in &a.runs {
            if vcn < base + *count {
                return if *lcn == u64::MAX {
                    None
                } else {
                    Some(*lcn + (vcn - base))
                };
            }
            base += *count;
        }
        None
    }

    /// Read an NTFS compressed stream: data is split into compression units of
    /// 2^comp_unit clusters; inside a unit each 4 KiB block carries a 2-byte
    /// header (0 = hole, 0x8000 = stored, otherwise LZNT1 compressed).
    fn read_compressed(&self, a: &Attr) -> Result<Vec<u8>> {
        let cs = self.cluster_size as usize;
        let exp = if a.comp_unit == 0 { 4 } else { a.comp_unit as usize };
        let unit_clusters = 1usize << exp;
        let unit_bytes = unit_clusters * cs;
        let total = a.real_size as usize;
        let mut out: Vec<u8> = Vec::with_capacity(total.min(64 << 20));
        let nunits = (total + unit_bytes - 1) / unit_bytes;
        for u in 0..nunits {
            let mut buf = vec![0u8; unit_bytes];
            let mut allocated = false;
            for i in 0..unit_clusters {
                if let Some(lcn) = self.cluster_at(a, (u * unit_clusters + i) as u64) {
                    let b = read_vec(&*self.dev, self.lcn_to_offset(lcn), cs)?;
                    buf[i * cs..i * cs + cs].copy_from_slice(&b);
                    allocated = true;
                }
            }
            if !allocated {
                out.resize(out.len() + unit_bytes, 0);
                continue;
            }
            let mut pos = 0usize;
            let mut produced = 0usize;
            while produced < unit_bytes && pos + 2 <= buf.len() {
                let hdr = u16::from_le_bytes([buf[pos], buf[pos + 1]]) as usize;
                pos += 2;
                if hdr == 0 {
                    // rest of this unit is a hole
                    out.resize(out.len() + (unit_bytes - produced), 0);
                    break;
                }
                if hdr & 0x8000 != 0 {
                    let size = (hdr & 0x7fff) + 1;
                    let end = (pos + size).min(buf.len());
                    out.extend_from_slice(&buf[pos..end]);
                    out.resize(out.len() + (4096 - (end - pos)), 0);
                    pos = end;
                } else {
                    let size = (hdr & 0x0fff) + 1;
                    let end = (pos + size).min(buf.len());
                    let chunk = lznt1_decompress(&buf[pos..end], 4096);
                    out.extend_from_slice(&chunk);
                    if chunk.len() < 4096 {
                        out.resize(out.len() + (4096 - chunk.len()), 0);
                    }
                    pos = end;
                }
                produced += 4096;
            }
        }
        out.truncate(total);
        Ok(out)
    }

    pub fn read_stream(&self, a: &Attr) -> Result<Vec<u8>> {
        if a.flags & FLAG_ENCRYPTED != 0 {
            return Err(Error::new("ntfs: this stream is EFS-encrypted; decrypting needs the user's EFS key"));
        }
        if a.flags & FLAG_COMPRESSED != 0 {
            return self.read_compressed(a);
        }
        if !a.non_resident {
            return Ok(a.value.clone());
        }
        let want = a.real_size as usize;
        let mut out = Vec::with_capacity(want.min(64 << 20));
        let cs = self.cluster_size as u64;
        let mut vcn = 0u64;
        for (lcn, count) in &a.runs {
            if out.len() >= want {
                break;
            }
            if *lcn == u64::MAX {
                let n = (*count * cs) as usize;
                let take = n.min(want.saturating_sub(out.len()));
                out.resize(out.len() + take, 0);
            } else {
                let mut left = *count;
                let mut cur = *lcn;
                while left > 0 && out.len() < want {
                    let n = cs.min((want - out.len()) as u64).min(left * cs);
                    let b = read_vec(&*self.dev, self.lcn_to_offset(cur), n as usize)?;
                    out.extend_from_slice(&b);
                    let advanced = (n + cs - 1) / cs;
                    cur += advanced;
                    left -= advanced.min(left);
                }
            }
            vcn += count;
        }
        let _ = vcn;
        out.truncate(want);
        Ok(out)
    }

    fn dir_items(&self, rec: &Record) -> Result<Vec<DirItem>> {
        let mut out = Vec::new();
        for a in &rec.attrs {
            if a.kind == ATTR_INDEX_ROOT && a.value.len() >= 32 {
                self.parse_index_entries(&a.value[16..], &mut out);
            }
        }
        // index allocation blocks
        let alloc = rec.attrs.iter().find(|a| a.kind == ATTR_INDEX_ALLOCATION);
        if let Some(a) = alloc {
            let data = self.read_stream(a)?;
            let bs = self.effective_index_block_size(rec);
            let mut pos = 0usize;
            while bs >= 0x30 && pos + bs <= data.len() {
                let blk = &data[pos..pos + bs];
                if &blk[0..4] == b"INDX" {
                    let usa_off = rd_le16(blk, 4) as usize;
                    let usa_cnt = rd_le16(blk, 6) as usize;
                    let mut b = blk.to_vec();
                    if usa_cnt > 0 && usa_off + usa_cnt * 2 <= b.len() {
                        let block = self.bytes_per_sector as usize;
                        for i in 1..usa_cnt {
                            let end = i * block;
                            if end > b.len() {
                                break;
                            }
                            b[end - 2] = b[usa_off + i * 2];
                            b[end - 1] = b[usa_off + i * 2 + 1];
                        }
                    }
                    // INDEX_HEADER at 0x18
                    if b.len() > 0x18 {
                        self.parse_index_entries(&b[0x18..], &mut out);
                    }
                }
                pos += bs;
            }
        }
        // dedupe by name (root + allocation may both contain entries)
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out.dedup_by(|a, b| a.name == b.name);
        Ok(out)
    }

    fn parse_index_entries(&self, hdr: &[u8], out: &mut Vec<DirItem>) {
        if hdr.len() < 16 {
            return;
        }
        let entry_off = rd_le32(hdr, 0) as usize;
        let index_len = rd_le32(hdr, 4) as usize;
        if entry_off >= hdr.len() {
            return;
        }
        let mut pos = entry_off;
        let end = index_len.min(hdr.len());
        while pos + 16 <= end {
            let file_ref = rd_le64(hdr, pos);
            let entry_len = rd_le16(hdr, pos + 8) as usize;
            let key_len = rd_le16(hdr, pos + 10) as usize;
            let flags = rd_le16(hdr, pos + 12);
            if entry_len < 16 || pos + entry_len > hdr.len() {
                break;
            }
            if flags & 0x2 != 0 {
                break; // last entry
            }
            let key = &hdr[pos + 16..(pos + 16 + key_len).min(hdr.len())];
            if key.len() >= 66 {
                let name_len = key[64] as usize;
                let namespace = key[65];
                let name = utf16_name(&key[66..(66 + name_len * 2).min(key.len())]);
                let real_size = rd_le64(key, 48);
                let attr_flags = rd_le32(key, 56);
                if namespace != 2 && !name.is_empty() {
                    out.push(DirItem {
                        name,
                        mft_ref: file_ref & 0x0000_ffff_ffff_ffff,
                        is_dir: attr_flags & 0x1000_0000 != 0,
                        size: real_size,
                    });
                }
            }
            pos += entry_len;
        }
    }

    fn root(&self) -> Result<Record> {
        self.record(5)
    }

    pub fn list(&self, path: &str) -> Result<Vec<DirItem>> {
        let rec = self.resolve_record(path)?;
        if !rec.is_dir {
            return Err(Error::new(format!("ntfs: {path} is not a directory")));
        }
        self.dir_items(&rec)
    }

    fn resolve_record(&self, path: &str) -> Result<Record> {
        let mut rec = self.root()?;
        for part in path.split('/').filter(|s| !s.is_empty()) {
            let items = self.dir_items(&rec)?;
            let it = items
                .iter()
                .find(|i| self.names_equal(&i.name, part))
                .ok_or_else(|| Error::new(format!(
                    "ntfs: {path}: not found (missing component {part:?})"
                )))?;
            rec = self.record(it.mft_ref)?;
        }
        Ok(rec)
    }

    /// All data streams of a file, including alternate data streams ($DATA:name).
    pub fn streams(&self, path: &str) -> Result<Vec<(String, u64)>> {
        let rec = self.resolve_record(path)?;
        let mut out = Vec::new();
        for a in &rec.attrs {
            if a.kind != ATTR_DATA {
                continue;
            }
            let size = if a.non_resident {
                a.real_size
            } else {
                a.value.len() as u64
            };
            out.push((a.name.clone(), size));
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(out)
    }

    /// Read a named alternate data stream (`stream` empty reads the default one).
    pub fn read_stream_named(&self, path: &str, stream: &str) -> Result<Vec<u8>> {
        let rec = self.resolve_record(path)?;
        let a = rec
            .attrs
            .iter()
            .find(|a| a.kind == ATTR_DATA && self.names_equal(&a.name, stream))
            .ok_or_else(|| Error::new(format!("ntfs: {path} has no stream {stream:?}")))?;
        self.read_stream(a)
    }

    fn reparse_target_from_bytes(v: &[u8]) -> Option<String> {
        if v.len() < 16 {
            return None;
        }
        let tag = rd_le32(v, 0);
        // 0xA000000C = symbolic link, 0xA0000003 = mount point (junction)
        let base = match tag {
            IO_REPARSE_TAG_SYMLINK => 20usize,
            IO_REPARSE_TAG_MOUNT_POINT => 16usize,
            _ => return None,
        };
        let sub_off = rd_le16(v, 8) as usize;
        let sub_len = rd_le16(v, 10) as usize;
        let start = base.checked_add(sub_off)?;
        if sub_len == 0 || start.checked_add(sub_len)? > v.len() {
            return None;
        }
        let units: Vec<u16> = v[start..start + sub_len]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        Some(String::from_utf16_lossy(&units))
    }

    fn record_reparse_target(&self, rec: &Record) -> Result<Option<String>> {
        let Some(a) = rec.attrs.iter().find(|a| a.kind == ATTR_REPARSE) else {
            return Ok(None);
        };
        let v = if a.non_resident {
            self.read_stream(a)?
        } else {
            a.value.clone()
        };
        Ok(Self::reparse_target_from_bytes(&v))
    }

    /// Target of a symlink / junction, if the file carries a reparse point.
    pub fn read_link(&self, path: &str) -> Result<Option<String>> {
        let rec = self.resolve_record(path)?;
        self.record_reparse_target(&rec)
    }

    /// Range read over the $DATA runlist; resident and compressed streams fall
    /// back to a full decode (compression units are not addressable).
    fn read_stream_range(&self, a: &Attr, offset: u64, len: usize) -> Result<Vec<u8>> {
        if a.flags & FLAG_ENCRYPTED != 0 {
            return Err(Error::new("ntfs: this stream is EFS-encrypted; decrypting needs the user's EFS key"));
        }
        let size = a.real_size;
        if len == 0 || offset >= size {
            return Ok(Vec::new());
        }
        let n = ((size - offset) as usize).min(len);
        if !a.non_resident || a.flags & FLAG_COMPRESSED != 0 {
            let all = self.read_stream(a)?;
            let start = (offset as usize).min(all.len());
            let end = (start + n).min(all.len());
            return Ok(all[start..end].to_vec());
        }
        let cs = self.cluster_size as u64;
        let mut out = Vec::with_capacity(n);
        let mut vcn = 0u64;
        for (lcn, count) in &a.runs {
            let run_start = vcn * cs;
            let run_end = run_start + *count * cs;
            let s = offset.max(run_start);
            let e = (offset + n as u64).min(run_end);
            if s < e {
                if *lcn == u64::MAX {
                    out.resize(out.len() + (e - s) as usize, 0);
                } else {
                    let phys = *lcn * cs + (s - run_start);
                    out.extend_from_slice(&read_vec(&*self.dev, phys, (e - s) as usize)?);
                }
            }
            vcn += *count;
            if run_end >= offset + n as u64 {
                break;
            }
        }
        out.truncate(n);
        Ok(out)
    }

    pub fn read_range(&self, path: &str, offset: u64, len: usize) -> Result<Vec<u8>> {
        let rec = self.resolve_record(path)?;
        if rec.is_dir {
            return Err(Error::new(format!("ntfs: {path} is a directory")));
        }
        match rec.attrs.iter().find(|a| a.kind == ATTR_DATA && a.name.is_empty()) {
            Some(a) => self.read_stream_range(a, offset, len),
            None => Ok(Vec::new()),
        }
    }

    pub fn read_file(&self, path: &str) -> Result<Vec<u8>> {
        let rec = self.resolve_record(path)?;
        if rec.is_dir {
            return Err(Error::new(format!("ntfs: {path} is a directory")));
        }
        match rec.attrs.iter().find(|a| a.kind == ATTR_DATA && a.name.is_empty()) {
            Some(a) => self.read_stream(a),
            // Some system files carry no unnamed $DATA at all; they are empty.
            None => Ok(Vec::new()),
        }
    }

    fn meta_from_record(&self, rec: &Record, mft_ref: u64) -> Result<Meta> {
        let mut size = 0u64;
        let mut mtime = 0u32;
        let mut ctime = 0u32;
        for a in &rec.attrs {
            if a.kind == ATTR_DATA && a.name.is_empty() {
                size = a.real_size;
            }
            if a.kind == ATTR_STANDARD_INFO && a.value.len() >= 32 {
                // NTFS SI: creation@0, alteration (mtime)@8, MFT change@16.
                ctime = filetime_to_unix(rd_le64(&a.value, 16));
                mtime = filetime_to_unix(rd_le64(&a.value, 8));
            }
        }
        let target = self.record_reparse_target(rec)?;
        let nlink = if rec.is_dir {
            1
        } else {
            self.record_link_count(rec.number, rec)?
        };
        Ok(Meta {
            is_dir: rec.is_dir,
            size,
            mtime,
            ctime,
            mft_ref: mft_ref.max(rec.number),
            nlink,
            is_symlink: target.is_some(),
            link_target: target,
        })
    }

    pub fn meta(&self, path: &str, mft_ref: u64) -> Result<Meta> {
        let rec = if path.is_empty() { self.root()? } else { self.resolve_record(path)? };
        self.meta_from_record(&rec, mft_ref)
    }

    /// Metadata for an already-resolved MFT record reference.
    pub fn meta_by_ref(&self, mft_ref: u64) -> Result<Meta> {
        let rec = self.record(mft_ref & 0x0000_ffff_ffff_ffff)?;
        self.meta_from_record(&rec, mft_ref & 0x0000_ffff_ffff_ffff)
    }

    pub fn info(&self) -> Vec<(String, String)> {
        vec![
            ("type".into(), "ntfs".into()),
            ("bytes_per_sector".into(), self.bytes_per_sector.to_string()),
            ("sectors_per_cluster".into(), self.sectors_per_cluster.to_string()),
            ("cluster_size".into(), self.cluster_size.to_string()),
            ("mft_record_size".into(), self.mft_record_size.to_string()),
            ("index_block_size".into(), self.index_block_size.to_string()),
            ("mft_lcn".into(), self.mft_lcn.to_string()),
            ("mft_runs".into(), self.mft_runs.len().to_string()),
            ("volume_bytes".into(), (self.total_sectors * self.bytes_per_sector as u64).to_string()),
            ("serial".into(), format!("{:016x}", self.serial)),
            ("volume_label".into(), self.volume_label.clone()),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::{
        compare_index_keys_with_upcase, default_upcase_table, parse_runlist, utf16_name,
    };
    use std::cmp::Ordering;

    fn key_of(name: &str) -> Vec<u8> {
        let units: Vec<u16> = name.encode_utf16().collect();
        let mut k = vec![0u8; 66];
        k[64] = units.len() as u8;
        for u in units {
            k.extend_from_slice(&u.to_le_bytes());
        }
        k
    }

    #[test]
    fn collation_is_one_to_one_upcase_not_full_uppercase() {
        let up = default_upcase_table();
        // "strasse" vs "straße": naive to_uppercase() expands ß->SS and ties;
        // NTFS compares one UTF-16 code unit at a time: 'S' (0x53) < 'ß' (0xdf).
        assert_eq!(
            compare_index_keys_with_upcase(&up, &key_of("strasse"), &key_of("straße")),
            Ordering::Less
        );
    }

    #[test]
    fn collation_non_bmp_uses_utf16_code_units() {
        let up = default_upcase_table();
        // U+1F600 encodes as D83D DE00, which sorts before U+E000 by UTF-16
        // code unit (but after it by Unicode scalar value).
        assert_eq!(
            compare_index_keys_with_upcase(&up, &key_of("😀"), &key_of("\u{e000}")),
            Ordering::Less
        );
    }

    #[test]
    fn collation_uses_volume_upcase_then_raw_case() {
        let mut up = default_upcase_table();
        // Map 'x' -> 'B' so upcase comparison ties, then raw code units break
        // the tie: 'x' (0x78) > 'B' (0x42).
        up['x' as usize] = 'B' as u16;
        assert_eq!(
            compare_index_keys_with_upcase(&up, &key_of("x"), &key_of("B")),
            Ordering::Greater
        );
    }

    #[test]
    fn utf16_name_preserves_surrogate_pairs() {
        let bytes: Vec<u8> = "😀x\0".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        assert_eq!(utf16_name(&bytes), "😀x");
    }

    #[test]
    fn runlist_single() {
        // length 0x21 (33 clusters) at lcn 0x100
        let runs = parse_runlist(&[0x21, 0x21, 0x00, 0x01, 0x00, 0x00]);
        assert_eq!(runs, vec![(0x100, 0x21)]);
    }

    #[test]
    fn runlist_negative_delta_and_sparse() {
        // run at 100 len 4, then delta -20 len 2, then sparse len 7
        let runs = parse_runlist(&[0x11, 0x04, 0x64, 0x11, 0x02, 0xec, 0x01, 0x07, 0x00]);
        assert_eq!(runs, vec![(0x64, 4), (0x50, 2), (u64::MAX, 7)]);
    }

    #[test]
    fn runlist_two_byte_offset() {
        // delta 0x0100 -> 256, length 8
        // header 0x21: 1-byte length, 2-byte offset
        let runs = parse_runlist(&[0x21, 0x08, 0x00, 0x01, 0x00]);
        assert_eq!(runs, vec![(0x100, 8)]);
    }
}

// ---------------------------------------------------------------------------
// write support
// ---------------------------------------------------------------------------

const MFT_BITMAP_ATTR: u32 = 0xb0;
const MFT_RECORD_BITMAP: u64 = 0;

fn now_filetime() -> u64 {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    (secs + 11_644_473_600) * 10_000_000
}

fn utf16_bytes(name: &str) -> Vec<u8> {
    let mut v = Vec::new();
    for u in name.encode_utf16() {
        v.extend_from_slice(&u.to_le_bytes());
    }
    v
}

fn index_key_flags(
    parent: u64,
    name: &str,
    is_dir: bool,
    alloc: u64,
    real: u64,
    times: (u64, u64, u64, u64),
    file_attrs: u32,
) -> Vec<u8> {
    let mut k = vec![0u8; 66];
    k[0..8].copy_from_slice(&parent.to_le_bytes());
    k[8..16].copy_from_slice(&times.0.to_le_bytes());
    k[16..24].copy_from_slice(&times.1.to_le_bytes());
    k[24..32].copy_from_slice(&times.2.to_le_bytes());
    k[32..40].copy_from_slice(&times.3.to_le_bytes());
    k[40..48].copy_from_slice(&alloc.to_le_bytes());
    k[48..56].copy_from_slice(&real.to_le_bytes());
    let flags: u32 = if is_dir {
        0x1000_0000 | FILE_ATTR_DIRECTORY
    } else {
        file_attrs | FILE_ATTR_ARCHIVE
    };
    k[56..60].copy_from_slice(&flags.to_le_bytes());
    let nm = utf16_bytes(name);
    k[64] = name.encode_utf16().count() as u8;
    k[65] = 1; // Win32 namespace
    k.extend_from_slice(&nm);
    k
}

fn unix_to_filetime(secs: u32) -> u64 {
    (secs as u64 + 11_644_473_600) * 10_000_000
}

/// Encode an NTFS runlist. `lcn == u64::MAX` denotes a sparse run.
fn encode_runlist(runs: &[(u64, u64)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut prev: i64 = 0;
    for &(lcn, len) in runs {
        if len == 0 {
            continue;
        }
        let mut lb: Vec<u8> = Vec::new();
        let mut v = len;
        while v > 0 {
            lb.push((v & 0xff) as u8);
            v >>= 8;
        }
        if lcn == u64::MAX {
            out.push(lb.len() as u8);
            out.extend_from_slice(&lb);
            continue;
        }
        let mut ob: Vec<u8> = Vec::new();
        let mut d = lcn as i64 - prev;
        while d != 0 && d != -1 {
            ob.push((d & 0xff) as u8);
            d >>= 8;
        }
        if ob.is_empty() {
            ob.push(0);
        }
        out.push((lb.len() as u8) | ((ob.len() as u8) << 4));
        out.extend_from_slice(&lb);
        out.extend_from_slice(&ob);
        prev = lcn as i64;
    }
    out.push(0);
    out
}

fn runs_from_clusters(clusters: &[u64]) -> Vec<(u64, u64)> {
    let mut runs: Vec<(u64, u64)> = Vec::new();
    for &c in clusters {
        match runs.last_mut() {
            Some((s, l)) if *s != u64::MAX && *s + *l == c => *l += 1,
            _ => runs.push((c, 1)),
        }
    }
    runs
}

fn trim_sparse_tail(runs: &[(u64, u64)], keep_total: u64) -> (Vec<(u64, u64)>, Vec<u64>) {
    let mut kept = Vec::new();
    let mut freed = Vec::new();
    let mut remaining = keep_total;
    for &(lcn, count) in runs {
        if remaining == 0 {
            if lcn != u64::MAX {
                for k in 0..count {
                    freed.push(lcn + k);
                }
            }
            continue;
        }
        let take = count.min(remaining);
        if take > 0 {
            kept.push((lcn, take));
            remaining -= take;
        }
        if take < count && lcn != u64::MAX {
            for k in take..count {
                freed.push(lcn + k);
            }
        }
    }
    (kept, freed)
}

fn runs_physical_count(runs: &[(u64, u64)]) -> u64 {
    runs.iter().filter(|(l, _)| *l != u64::MAX).map(|(_, c)| *c).sum()
}

fn runs_total_count(runs: &[(u64, u64)]) -> u64 {
    runs.iter().map(|(_, c)| *c).sum()
}

fn clusters_from_runs(runs: &[(u64, u64)]) -> Vec<u64> {
    let mut out = Vec::new();
    for &(lcn, count) in runs {
        if lcn == u64::MAX {
            continue;
        }
        for k in 0..count {
            out.push(lcn + k);
        }
    }
    out
}

fn append_sparse_runs(runs: &[(u64, u64)], extra: u64) -> Vec<(u64, u64)> {
    let mut out = runs.to_vec();
    if extra == 0 {
        return out;
    }
    match out.last_mut() {
        Some((lcn, count)) if *lcn == u64::MAX => *count += extra,
        _ => out.push((u64::MAX, extra)),
    }
    out
}

fn index_entry(file_ref: u64, key: &[u8], last: bool, child_vcn: Option<u64>) -> Vec<u8> {
    let mut flags = 0u16;
    if last {
        flags |= 0x2;
    }
    if child_vcn.is_some() {
        flags |= 0x1;
    }
    let mut e = vec![0u8; 16];
    e[0..8].copy_from_slice(&file_ref.to_le_bytes());
    let total = 16 + key.len() + if child_vcn.is_some() { 8 } else { 0 };
    let total = (total + 7) & !7usize;
    e[8..10].copy_from_slice(&(total as u16).to_le_bytes());
    e[10..12].copy_from_slice(&(key.len() as u16).to_le_bytes());
    e[12..14].copy_from_slice(&flags.to_le_bytes());
    e.extend_from_slice(key);
    if let Some(v) = child_vcn {
        e.extend_from_slice(&v.to_le_bytes());
    }
    e.resize(total, 0);
    e
}

impl Ntfs {
    pub fn writable(&self) -> bool {
        self.dev.writable()
    }

    fn check_writable(&self) -> Result<()> {
        if !self.dev.writable() {
            return Err(Error::new("ntfs: image is read-only"));
        }
        Ok(())
    }

    /// Read an attribute's bytes (resident or through its runlist).
    fn attr_bytes(&self, a: &Attr) -> Result<Vec<u8>> {
        self.read_stream(a)
    }

    /// Read the whole allocated range of a non-resident attribute (used for
    /// $INDEX_ALLOCATION where real_size can be smaller than allocated_size,
    /// e.g. one 4 KiB index block in a 64 KiB cluster).
    fn attr_allocated_bytes(&self, a: &Attr) -> Result<Vec<u8>> {
        let mut b = a.clone();
        if b.non_resident && b.allocated_size > b.real_size {
            b.real_size = b.allocated_size;
        }
        self.read_stream(&b)
    }

    fn set_nonresident_real_size(&self, number: u64, kind: u32, name: &str, real: u64) -> Result<()> {
        let raw = self.read_mft_bytes(number)?;
        let mut attrs = self.collect_attributes(&raw)?;
        let mut found = false;
        for a in attrs.iter_mut() {
            if rd_le32(a, 0) != kind || a[8] == 0 {
                continue;
            }
            let nl = a[9] as usize;
            let no = rd_le16(a, 10) as usize;
            let an = if nl > 0 && no + nl * 2 <= a.len() {
                utf16_name(&a[no..no + nl * 2])
            } else {
                String::new()
            };
            if an != name {
                continue;
            }
            let alloc = rd_le64(a, 40);
            if real > alloc {
                return Err(Error::new("ntfs: real size exceeds allocated size"));
            }
            a[48..56].copy_from_slice(&real.to_le_bytes());
            a[56..64].copy_from_slice(&real.to_le_bytes());
            found = true;
            break;
        }
        if !found {
            return Err(Error::new("ntfs: non-resident attribute not found"));
        }
        self.write_attribute_list(number, &raw, &attrs)
    }

    /// Write into an attribute's stream at a logical offset.
    fn attr_write(&self, a: &Attr, offset: u64, data: &[u8]) -> Result<()> {
        if !a.non_resident {
            return Err(Error::new("ntfs: resident attribute write needs record rewrite"));
        }
        let cs = self.cluster_size as u64;
        let mut lcn_pos = 0u64;
        let mut done = 0usize;
        let mut want = offset;
        for (lcn, count) in &a.runs {
            let run_bytes = count * cs;
            if want >= run_bytes {
                want -= run_bytes;
                lcn_pos += count;
                continue;
            }
            if *lcn == u64::MAX {
                // sparse hole: nothing to write
                let n = (run_bytes - want).min((data.len() - done) as u64) as usize;
                done += n;
                want = 0;
                if done >= data.len() {
                    return Ok(());
                }
                continue;
            }
            let mut cur = *lcn + want / cs;
            let mut in_cluster = want % cs;
            while done < data.len() {
                let n = (cs - in_cluster).min((data.len() - done) as u64) as usize;
                self.dev
                    .write_at(&data[done..done + n], self.lcn_to_offset(cur) + in_cluster)?;
                done += n;
                cur += 1;
                in_cluster = 0;
                if done >= data.len() {
                    break;
                }
                if cur >= *lcn + count {
                    break;
                }
            }
            if done >= data.len() {
                return Ok(());
            }
            want = 0;
            let _ = lcn_pos;
        }
        if done != data.len() {
            return Err(Error::new("ntfs: write past end of attribute stream"));
        }
        Ok(())
    }

    fn mft_bitmap_attr(&self) -> Result<(Record, Attr)> {
        let rec = self.record(MFT_RECORD_BITMAP)?;
        let a = rec
            .attrs
            .iter()
            .find(|a| a.kind == MFT_BITMAP_ATTR)
            .cloned()
            .ok_or_else(|| Error::new("ntfs: $MFT has no $BITMAP attribute"))?;
        Ok((rec, a))
    }

    fn alloc_mft_record(&self) -> Result<u64> {
        let (_rec, a) = self.mft_bitmap_attr()?;
        let mut bmp = self.attr_bytes(&a)?;
        let cap = (bmp.len() * 8) as u64;
        for bit in 0..cap {
            let byte = (bit / 8) as usize;
            if bmp[byte] & (1 << (bit % 8)) == 0 {
                bmp[byte] |= 1 << (bit % 8);
                // the bitmap lives either resident in record 0 or in a stream
                if a.non_resident {
                    self.attr_write(&a, 0, &bmp)?;
                } else {
                    let mut raw = self.read_mft_bytes(MFT_RECORD_BITMAP)?;
                    let base = self.resident_value_offset(&raw, MFT_BITMAP_ATTR)?;
                    raw[base + byte] |= 1 << (bit % 8);
                    let _ = &mut raw;
                    self.write_record(MFT_RECORD_BITMAP, &raw)?;
                }
                return Ok(bit);
            }
        }
        Err(Error::new("ntfs: $MFT bitmap is full"))
    }

    /// Byte offset of a resident attribute value inside an MFT record image.
    fn resident_value_offset(&self, raw: &[u8], kind: u32) -> Result<usize> {
        let attrs_off = rd_le16(raw, 20) as usize;
        let used = (rd_le32(raw, 24) as usize).min(raw.len());
        let mut pos = attrs_off;
        while pos + 8 <= used {
            let k = rd_le32(raw, pos);
            if k == ATTR_END {
                break;
            }
            let len = rd_le32(raw, pos + 4) as usize;
            if len < 16 || pos + len > raw.len() {
                break;
            }
            if k == kind && raw[pos + 8] == 0 {
                let voff = rd_le16(raw, pos + 20) as usize;
                return Ok(pos + voff);
            }
            pos += len;
            pos = (pos + 7) & !7usize;
        }
        Err(Error::new(format!("ntfs: resident attribute {kind:#x} not found")))
    }

    /// Write an MFT record, applying the update sequence array.
    fn write_record(&self, number: u64, raw: &[u8]) -> Result<()> {
        let mut buf = raw.to_vec();
        let usa_off = rd_le16(&buf, 4) as usize;
        let usa_cnt = rd_le16(&buf, 6) as usize;
        let block = self.bytes_per_sector as usize;
        if usa_cnt > 1 && usa_off + usa_cnt * 2 <= buf.len() {
            let usn: u16 = 0x0100 + ((number as u16) & 0xff);
            buf[usa_off..usa_off + 2].copy_from_slice(&usn.to_le_bytes());
            for i in 1..usa_cnt {
                let end = i * block;
                if end > buf.len() {
                    break;
                }
                // remember the real bytes in the array, stamp the USN at the tail
                let lo = buf[end - 2];
                let hi = buf[end - 1];
                buf[usa_off + i * 2] = lo;
                buf[usa_off + i * 2 + 1] = hi;
                buf[end - 2..end].copy_from_slice(&usn.to_le_bytes());
            }
        }
        let off = self.mft_record_offset(number);
        if off == 0 {
            return Err(Error::new("ntfs: cannot write sparse MFT record"));
        }
        self.dev.write_at(&buf, off)?;
        // Keep $MFTMirr in sync for the mirrored prefix (4 records, or
        // cluster_size/mft_record_size records when one cluster holds more).
        let mirror_count = if (self.cluster_size as u64) <= 4 * self.mft_record_size as u64 {
            4
        } else {
            (self.cluster_size / self.mft_record_size) as u64
        };
        if number < mirror_count && self.mftmirr_lcn != 0 {
            let moff = self.lcn_to_offset(self.mftmirr_lcn)
                + number * self.mft_record_size as u64;
            let vol = self.total_sectors.saturating_mul(self.bytes_per_sector as u64);
            if moff + self.mft_record_size as u64 <= vol {
                self.dev.write_at(&buf, moff)?;
            }
        }
        Ok(())
    }

    fn volume_bitmap(&self) -> Result<(Attr, Vec<u8>)> {
        let rec = self.record(6)?;
        let a = rec
            .attrs
            .iter()
            .find(|a| a.kind == ATTR_DATA && a.name.is_empty())
            .cloned()
            .ok_or_else(|| Error::new("ntfs: $Bitmap has no data attribute"))?;
        let b = self.attr_bytes(&a)?;
        Ok((a, b))
    }

    fn alloc_clusters(&self, count: u64) -> Result<Vec<u64>> {
        if count == 0 {
            return Ok(Vec::new());
        }
        let (a, mut bmp) = self.volume_bitmap()?;
        let total = bmp.len() as u64 * 8;
        let mut got = Vec::new();
        let mut bit = 0u64;
        while bit < total && (got.len() as u64) < count {
            let byte = (bit / 8) as usize;
            if bmp[byte] & (1 << (bit % 8)) == 0 {
                bmp[byte] |= 1 << (bit % 8);
                got.push(bit);
            }
            bit += 1;
        }
        if got.len() as u64 != count {
            return Err(Error::new("ntfs: volume is full"));
        }
        // persist in chunks to keep the write path simple
        let mut i = 0usize;
        while i < bmp.len() {
            let n = (bmp.len() - i).min(1 << 20);
            self.attr_write(&a, i as u64, &bmp[i..i + n])?;
            i += n;
        }
        Ok(got)
    }

    fn free_clusters(&self, clusters: &[u64]) -> Result<()> {
        if clusters.is_empty() {
            return Ok(());
        }
        let (a, mut bmp) = self.volume_bitmap()?;
        for c in clusters {
            let byte = (*c / 8) as usize;
            if byte < bmp.len() {
                bmp[byte] &= !(1 << (*c % 8));
            }
        }
        let mut i = 0usize;
        while i < bmp.len() {
            let n = (bmp.len() - i).min(1 << 20);
            self.attr_write(&a, i as u64, &bmp[i..i + n])?;
            i += n;
        }
        Ok(())
    }

    fn build_nonresident_attr(
        &self,
        kind: u32,
        name: Option<&str>,
        runs: &[(u64, u64)],
        real_size: u64,
        flags: u16,
        comp_unit: u16,
    ) -> Vec<u8> {
        let name_units: Vec<u16> = name.map(|n| n.encode_utf16().collect()).unwrap_or_default();
        let hdr_len = 64 + name_units.len() * 2;
        let mut a = vec![0u8; hdr_len];
        a[0..4].copy_from_slice(&kind.to_le_bytes());
        a[8] = 1;
        a[9] = name_units.len() as u8;
        a[10..12].copy_from_slice(&64u16.to_le_bytes());
        a[12..14].copy_from_slice(&flags.to_le_bytes());
        let total_runs = runs_total_count(runs).saturating_sub(1);
        a[24..32].copy_from_slice(&total_runs.to_le_bytes());
        a[32..34].copy_from_slice(&(hdr_len as u16).to_le_bytes());
        a[34..36].copy_from_slice(&comp_unit.to_le_bytes());
        let allocated = runs_physical_count(runs) * self.cluster_size as u64;
        a[40..48].copy_from_slice(&allocated.to_le_bytes());
        a[48..56].copy_from_slice(&real_size.to_le_bytes());
        a[56..64].copy_from_slice(&real_size.to_le_bytes());
        for (i, u) in name_units.iter().enumerate() {
            a[64 + i * 2..64 + i * 2 + 2].copy_from_slice(&u.to_le_bytes());
        }
        a.extend_from_slice(&encode_runlist(runs));
        let total = (a.len() + 7) & !7usize;
        a[4..8].copy_from_slice(&(total as u32).to_le_bytes());
        a.resize(total, 0);
        a
    }

    /// Build a non-resident attribute of any kind holding `data`.  Returns
    /// the serialized attribute and every cluster allocated for it.
    fn build_nonresident_blob_attr(
        &self,
        kind: u32,
        name: Option<&str>,
        data: &[u8],
    ) -> Result<(Vec<u8>, Vec<u64>)> {
        let cs = self.cluster_size as u64;
        let nclusters = (data.len() as u64 + cs - 1) / cs;
        if nclusters == 0 {
            return Ok((self.resident_attr(kind, &[], name), Vec::new()));
        }
        let clusters = self.alloc_clusters(nclusters)?;
        for (i, &c) in clusters.iter().enumerate() {
            let start = i * self.cluster_size as usize;
            let end = (start + self.cluster_size as usize).min(data.len());
            let mut buf = vec![0u8; self.cluster_size as usize];
            if start < data.len() {
                buf[..end - start].copy_from_slice(&data[start..end]);
            }
            if let Err(e) = self.dev.write_at(&buf, self.lcn_to_offset(c)) {
                let _ = self.free_clusters(&clusters);
                return Err(e);
            }
        }
        let runs = runs_from_clusters(&clusters);
        let attr = self.build_nonresident_attr(kind, name, &runs, data.len() as u64, 0, 0);
        Ok((attr, clusters))
    }

    /// Build a $DATA attribute for `data`.  Returns the serialized attribute
    /// and every cluster allocated for it (empty for a resident attribute).
    fn build_data_attr_named(
        &self,
        name: &str,
        data: &[u8],
        force_nonresident: bool,
    ) -> Result<(Vec<u8>, Vec<u64>)> {
        let nm = if name.is_empty() { None } else { Some(name) };
        if !force_nonresident && data.len() <= 700 {
            return Ok((self.resident_attr(ATTR_DATA, data, nm), Vec::new()));
        }
        self.build_nonresident_blob_attr(ATTR_DATA, nm, data)
    }

    fn build_record_ex(
        &self,
        number: u64,
        seq: u16,
        parent: u64,
        name: &str,
        is_dir: bool,
        data_attr: Option<Vec<u8>>,
        extra_attrs: Vec<Vec<u8>>,
        times: (u64, u64, u64, u64),
        size: u64,
        file_attrs: u32,
    ) -> Result<Vec<u8>> {
        let units: Vec<u16> = name.encode_utf16().collect();
        if units.len() > 255 {
            return Err(Error::new("ntfs: file name is longer than 255 UTF-16 units"));
        }
        let rs = self.mft_record_size as usize;
        let mut r = vec![0u8; rs];
        r[0..4].copy_from_slice(b"FILE");
        r[4..6].copy_from_slice(&0x30u16.to_le_bytes());
        let usa_cnt = (rs / self.bytes_per_sector as usize + 1) as u16;
        r[6..8].copy_from_slice(&usa_cnt.to_le_bytes()); // sector fixup slots
        r[16..18].copy_from_slice(&seq.to_le_bytes());
        r[18..20].copy_from_slice(&1u16.to_le_bytes()); // one hard link on creation
        r[20..22].copy_from_slice(&0x38u16.to_le_bytes());
        r[22..24].copy_from_slice(&(if is_dir { 0x3u16 } else { 0x1u16 }).to_le_bytes());
        r[24..28].copy_from_slice(&(rs as u32).to_le_bytes());
        r[28..32].copy_from_slice(&(rs as u32).to_le_bytes());
        r[40..42].copy_from_slice(&5u16.to_le_bytes());
        r[44..48].copy_from_slice(&(number as u32).to_le_bytes());

        let mut attrs: Vec<Vec<u8>> = Vec::new();
        // $STANDARD_INFORMATION
        let mut si = vec![0u8; 72];
        si[0..4].copy_from_slice(&ATTR_STANDARD_INFO.to_le_bytes());
        si[8] = 0;
        si[10..12].copy_from_slice(&24u16.to_le_bytes());
        si[16..20].copy_from_slice(&48u32.to_le_bytes());
        si[20..22].copy_from_slice(&24u16.to_le_bytes());
        si[24..32].copy_from_slice(&times.0.to_le_bytes());
        si[32..40].copy_from_slice(&times.1.to_le_bytes());
        si[40..48].copy_from_slice(&times.2.to_le_bytes());
        si[48..56].copy_from_slice(&times.3.to_le_bytes());
        let si_flags = if is_dir {
            FILE_ATTR_DIRECTORY
        } else {
            file_attrs | FILE_ATTR_ARCHIVE
        };
        si[56..60].copy_from_slice(&si_flags.to_le_bytes());
        si[4..8].copy_from_slice(&72u32.to_le_bytes());
        attrs.push(si);
        // $FILE_NAME
        let key = index_key_flags(parent, name, is_dir, size, size, times, file_attrs);
        let mut fname = vec![0u8; 24];
        fname[0..4].copy_from_slice(&ATTR_FILE_NAME.to_le_bytes());
        fname[8] = 0;
        fname[10..12].copy_from_slice(&24u16.to_le_bytes());
        fname[16..20].copy_from_slice(&(key.len() as u32).to_le_bytes());
        fname[20..22].copy_from_slice(&24u16.to_le_bytes());
        fname.extend_from_slice(&key);
        let total = (fname.len() + 7) & !7usize;
        fname[4..8].copy_from_slice(&(total as u32).to_le_bytes());
        fname.resize(total, 0);
        attrs.push(fname);
        if let Some(d) = data_attr {
            attrs.push(d);
        }
        attrs.extend(extra_attrs);
        if is_dir {
            // empty $INDEX_ROOT for the new directory
            // the directory index attribute is named "$I30" (NTFS convention)
            let idx_name: Vec<u16> = "$I30".encode_utf16().collect();
            let mut ir = vec![0u8; 24 + idx_name.len() * 2];
            ir[0..4].copy_from_slice(&ATTR_INDEX_ROOT.to_le_bytes());
            ir[8] = 0;
            ir[9] = idx_name.len() as u8;
            ir[10..12].copy_from_slice(&24u16.to_le_bytes());
            for (i, u) in idx_name.iter().enumerate() {
                ir[24 + i * 2..24 + i * 2 + 2].copy_from_slice(&u.to_le_bytes());
            }
            let mut v: Vec<u8> = Vec::new();
            v.extend_from_slice(&ATTR_FILE_NAME.to_le_bytes()); // indexed attribute type
            v.extend_from_slice(&1u32.to_le_bytes()); // collation: file name
            v.extend_from_slice(&self.index_block_size.to_le_bytes());
            let cpi: u8 = if self.cluster_size <= self.index_block_size {
                (self.index_block_size / self.cluster_size) as u8
            } else {
                (self.index_block_size / self.bytes_per_sector) as u8
            };
            v.push(cpi);
            v.extend_from_slice(&[0, 0, 0]);
            // INDEX_HEADER
            v.extend_from_slice(&0x10u32.to_le_bytes()); // entries start right after header
            v.extend_from_slice(&0x20u32.to_le_bytes()); // used = header + last entry
            v.extend_from_slice(&0x20u32.to_le_bytes());
            v.extend_from_slice(&0u32.to_le_bytes());
            v.extend_from_slice(&index_entry(0, &[], true, None));
            ir[16..20].copy_from_slice(&(v.len() as u32).to_le_bytes());
            ir[20..22].copy_from_slice(&((24 + idx_name.len() * 2) as u16).to_le_bytes());
            ir.extend_from_slice(&v);
            let total = (ir.len() + 7) & !7usize;
            ir[4..8].copy_from_slice(&(total as u32).to_le_bytes());
            ir.resize(total, 0);
            attrs.push(ir);
        }
        attrs.sort_by_key(|a| rd_le32(a, 0));
        let mut pos = 0x38usize;
        for a in attrs {
            if pos + a.len() + 8 > rs {
                return Err(Error::new("ntfs: MFT record is too small for attributes"));
            }
            r[pos..pos + a.len()].copy_from_slice(&a);
            pos = (pos + a.len() + 7) & !7usize;
        }
        if pos + 8 > rs {
            return Err(Error::new("ntfs: MFT record is too small for attributes"));
        }
        r[pos..pos + 4].copy_from_slice(&ATTR_END.to_le_bytes());
        let used = pos + 8;
        r[24..28].copy_from_slice(&(used as u32).to_le_bytes());
        Ok(r)
    }

    fn build_runlist_attr(&self, kind: u32, clusters: &[u64], data_size: u64, name: Option<&str>) -> Vec<u8> {
        let runs = runs_from_clusters(clusters);
        self.build_nonresident_attr(kind, name, &runs, data_size, 0, 0)
    }

    fn resident_attr(&self, kind: u32, value: &[u8], name: Option<&str>) -> Vec<u8> {
        let name_units: Vec<u16> = name.map(|n| n.encode_utf16().collect()).unwrap_or_default();
        let value_off = 24 + name_units.len() * 2;
        let mut a = vec![0u8; value_off];
        a[0..4].copy_from_slice(&kind.to_le_bytes());
        a[8] = 0;
        a[9] = name_units.len() as u8;
        a[10..12].copy_from_slice(&24u16.to_le_bytes());
        a[16..20].copy_from_slice(&(value.len() as u32).to_le_bytes());
        a[20..22].copy_from_slice(&(value_off as u16).to_le_bytes());
        for (i, u) in name_units.iter().enumerate() {
            a[24 + i * 2..24 + i * 2 + 2].copy_from_slice(&u.to_le_bytes());
        }
        a.extend_from_slice(value);
        let total = (a.len() + 7) & !7usize;
        a[4..8].copy_from_slice(&(total as u32).to_le_bytes());
        a.resize(total, 0);
        a
    }

    fn raw_attr_name(a: &[u8]) -> String {
        if a.len() < 24 {
            return String::new();
        }
        let nl = a[9] as usize;
        let no = rd_le16(a, 10) as usize;
        if nl == 0 {
            return String::new();
        }
        if no + nl * 2 > a.len() {
            return String::new();
        }
        utf16_name(&a[no..no + nl * 2])
    }

    fn raw_attr_matches(&self, a: &[u8], kind: u32, name: &str) -> bool {
        rd_le32(a, 0) == kind && self.names_equal(&Self::raw_attr_name(a), name)
    }

    fn attr_insert_pos(attrs: &[Vec<u8>], kind: u32) -> usize {
        for (i, a) in attrs.iter().enumerate() {
            if rd_le32(a, 0) > kind {
                return i;
            }
        }
        attrs.len()
    }

    fn insert_attribute_raw(&self, number: u64, attr: &[u8]) -> Result<()> {
        let raw = self.read_mft_bytes(number)?;
        let mut attrs = self.collect_attributes(&raw)?;
        let kind = rd_le32(attr, 0);
        let at = Self::attr_insert_pos(&attrs, kind);
        attrs.insert(at, attr.to_vec());
        self.write_attribute_list(number, &raw, &attrs)
    }

    fn remove_attribute_named(&self, number: u64, kind: u32, name: &str) -> Result<()> {
        let raw = self.read_mft_bytes(number)?;
        let mut attrs = self.collect_attributes(&raw)?;
        let before = attrs.len();
        attrs.retain(|a| !self.raw_attr_matches(a, kind, name));
        if attrs.len() == before {
            return Ok(());
        }
        self.write_attribute_list(number, &raw, &attrs)
    }

    fn index_entry_key(e: &[u8]) -> Option<&[u8]> {
        if e.len() < 26 {
            return None;
        }
        let klen = rd_le16(e, 10) as usize;
        if klen < 66 || 16 + klen > e.len() {
            return None;
        }
        Some(&e[16..16 + klen])
    }

    /// Turn an empty-of-allocation directory into a B+tree: one INDX block holds
    /// every entry, the resident root shrinks to a subnode pointer.
    fn create_index_allocation(
        &self,
        dir_rec: &Record,
        entries: &mut Vec<(u64, Vec<u8>)>,
    ) -> Result<()> {
        let cs = self.cluster_size as usize;
        let bps = self.bytes_per_sector as usize;
        // Keep the index block size from $INDEX_ROOT. It may be smaller than
        // the cluster; allocation is still rounded up to whole clusters.
        let bs = self.effective_index_block_size(dir_rec);
        if bs < bps || bs % bps != 0 || cs == 0 {
            return Err(Error::new("ntfs: bad index block size"));
        }
        let nclusters = ((bs + cs - 1) / cs).max(1) as u64;
        let clusters = self.alloc_clusters(nclusters)?;
        let usa_off = 0x28usize;
        let usa_cnt = bs / bps + 1;
        let entry_off = ((usa_off + usa_cnt * 2 + 7) & !7usize) - 0x18;
        let hdr = 0x18usize;
        let start = hdr + entry_off;
        // Keep the first INDX block sorted with the same $UpCase collation as
        // the resident root and the rebuild path. A new directory that spills
        // directly into $INDEX_ALLOCATION has no later rebuild to fix it.
        entries.sort_by(|a, b| {
            let ka = Self::index_entry_key(&a.1).unwrap_or(&[]);
            let kb = Self::index_entry_key(&b.1).unwrap_or(&[]);
            self.compare_index_keys(ka, kb)
        });
        let mut body: Vec<u8> = Vec::new();
        for (_, e) in entries.iter() {
            body.extend_from_slice(e);
        }
        body.extend_from_slice(&index_entry(0, &[], true, None));
        if start + body.len() > bs {
            self.free_clusters(&clusters)?;
            return Err(Error::new("ntfs: entries do not fit into one INDX block"));
        }
        let mut blk = vec![0u8; bs];
        blk[0..4].copy_from_slice(b"INDX");
        blk[4..6].copy_from_slice(&(usa_off as u16).to_le_bytes());
        blk[6..8].copy_from_slice(&(usa_cnt as u16).to_le_bytes());
        // 0x10 holds the VCN of this index block (0 for the first one), not its LCN
        blk[0x10..0x18].copy_from_slice(&0u64.to_le_bytes());
        let idx_len = entry_off + body.len();
        blk[hdr..hdr + 4].copy_from_slice(&(entry_off as u32).to_le_bytes());
        blk[hdr + 4..hdr + 8].copy_from_slice(&(idx_len as u32).to_le_bytes());
        // allocated size covers the whole block body (block size minus the INDX header)
        blk[hdr + 8..hdr + 12].copy_from_slice(&((bs - hdr) as u32).to_le_bytes());
        blk[hdr + 12..hdr + 16].copy_from_slice(&0u32.to_le_bytes());
        blk[start..start + body.len()].copy_from_slice(&body);
        let usn = [0x01u8, 0x00];
        blk[usa_off..usa_off + 2].copy_from_slice(&usn);
        for i in 1..usa_cnt {
            let end = i * bps;
            blk[usa_off + i * 2] = blk[end - 2];
            blk[usa_off + i * 2 + 1] = blk[end - 1];
            blk[end - 2..end].copy_from_slice(&usn);
        }
        self.dev.write_at(&blk, self.lcn_to_offset(clusters[0]))?;
        let alloc_attr = self.build_runlist_attr(ATTR_INDEX_ALLOCATION, &clusters, bs as u64, Some("$I30"));
        let bmp_attr = self.resident_attr(0xb0, &[0x01], Some("$I30"));
        self.insert_attribute_raw(dir_rec.number, &alloc_attr)?;
        self.insert_attribute_raw(dir_rec.number, &bmp_attr)?;
        let mut v: Vec<u8> = Vec::new();
        v.extend_from_slice(&ATTR_FILE_NAME.to_le_bytes());
        v.extend_from_slice(&1u32.to_le_bytes());
        v.extend_from_slice(&(bs as u32).to_le_bytes());
        v.push(1);
        v.extend_from_slice(&[0, 0, 0]);
        let term = index_entry(0, &[], true, Some(0));
        let used = 0x10 + term.len();
        v.extend_from_slice(&0x10u32.to_le_bytes());
        v.extend_from_slice(&(used as u32).to_le_bytes());
        v.extend_from_slice(&(used as u32).to_le_bytes());
        // flag 0x01: this index has $INDEX_ALLOCATION blocks of its own
        v.extend_from_slice(&1u32.to_le_bytes());
        v.extend_from_slice(&term);
        self.rewrite_attribute(dir_rec.number, ATTR_INDEX_ROOT, &v)
    }

    fn insert_index_entry(
        &self,
        dir_rec: &Record,
        child_ref: u64,
        key: &[u8],
    ) -> Result<()> {
        // 1) try the resident $INDEX_ROOT
        let root = dir_rec
            .attrs
            .iter()
            .find(|a| a.kind == ATTR_INDEX_ROOT)
            .ok_or_else(|| Error::new("ntfs: directory has no $INDEX_ROOT"))?;
        let mut val = root.value.clone();
        let hdr = 16usize;
        let entry_off = rd_le32(&val, hdr) as usize;
        let used = rd_le32(&val, hdr + 4) as usize;
        // the resident value may grow into the record's free space; rewrite_attribute
        // relocates the following attributes when that happens
        let raw_now = self.read_mft_bytes(dir_rec.number)?;
        let used_now = rd_le32(&raw_now, 24) as usize;
        // keep a little headroom so the $INDEX_ALLOCATION / $BITMAP attributes can
        // still be inserted once this directory outgrows its resident index
        const RESERVE: usize = 256;
        let capacity = val.len() + (self.mft_record_size as usize).saturating_sub(used_now + RESERVE);
        let start = hdr + entry_off;
        let region_end = (hdr + used).min(val.len());
        // split current entries: everything but the final terminator
        let mut items: Vec<(u64, Vec<u8>)> = Vec::new();
        let mut term: Option<Vec<u8>> = None;
        let mut p = start;
        while p + 16 <= region_end {
            let fr = rd_le64(&val, p);
            let elen = rd_le16(&val, p + 8) as usize;
            let klen = rd_le16(&val, p + 10) as usize;
            let fl = rd_le16(&val, p + 12);
            if elen < 16 || p + elen > val.len() {
                break;
            }
            let e = val[p..p + elen].to_vec();
            if fl & 0x2 != 0 {
                term = Some(e);
                break;
            }
            items.push((fr, e));
            let _ = klen;
            p += elen;
        }
        let Some(term) = term else {
            return Err(Error::new("ntfs: malformed directory index"));
        };
        let new_entry = index_entry(child_ref, key, false, None);
        // Insert by the volume's $I30 collation ($UpCase 1:1 UTF-16 code
        // units), comparing full $FILE_NAME keys as raw bytes. Using Rust
        // to_uppercase()/chars here splits surrogate pairs and expands ß to SS,
        // producing an unsorted resident $INDEX_ROOT for ntfs-3g/Windows.
        let mut at = items.len();
        for (i, (_fr, e)) in items.iter().enumerate() {
            if let Some(old_key) = Self::index_entry_key(e) {
                if self.compare_index_keys(key, old_key).is_lt() {
                    at = i;
                    break;
                }
            }
        }
        items.insert(at, (child_ref, new_entry));
        // re-serialize
        let mut body: Vec<u8> = Vec::new();
        for (_fr, e) in &items {
            body.extend_from_slice(e);
        }
        body.extend_from_slice(&term);
        let need = hdr + entry_off + body.len();
        let has_alloc = dir_rec.attrs.iter().any(|a| a.kind == ATTR_INDEX_ALLOCATION);
        if !has_alloc && need <= capacity.min(self.mft_record_size as usize) {
            if val.len() < need {
                val.resize(need, 0);
            } else {
                val.truncate(need);
            }
            val[hdr + entry_off..hdr + entry_off + body.len()].copy_from_slice(&body);
            val[hdr + 4..hdr + 8].copy_from_slice(&((entry_off + body.len()) as u32).to_le_bytes());
            val[hdr + 8..hdr + 12].copy_from_slice(&((entry_off + body.len()) as u32).to_le_bytes());
            return self.rewrite_attribute(dir_rec.number, ATTR_INDEX_ROOT, &val);
        }
        // 2) create the first $INDEX_ALLOCATION block, moving all entries into it
        if !dir_rec.attrs.iter().any(|a| a.kind == ATTR_INDEX_ALLOCATION) {
            self.create_index_allocation(dir_rec, &mut items)?;
            return Ok(());
        }
        // 3) when $INDEX_ALLOCATION already exists, merge and rebuild the
        // whole index so separators and leaf key ranges stay consistent.
        if dir_rec.attrs.iter().any(|a| a.kind == ATTR_INDEX_ALLOCATION) {
            let mut entries = self.flatten_dir_entries(dir_rec)?;
            entries.push((child_ref, key.to_vec()));
            return self.rebuild_dir_index(dir_rec.number, &entries);
        }
        // Fallback for an allocation without a resident root (should not occur).
        let alloc = dir_rec
            .attrs
            .iter()
            .find(|a| a.kind == ATTR_INDEX_ALLOCATION)
            .ok_or_else(|| Error::new("ntfs: directory index is full (no $INDEX_ALLOCATION)"))?;
        let bs = self.effective_index_block_size(dir_rec);
        let mut data = self.attr_bytes(alloc)?;
        let mut off = 0usize;
        while off + bs <= data.len() {
            let mut blk = data[off..off + bs].to_vec();
            if &blk[0..4] != b"INDX" {
                off += bs;
                continue;
            }
            // apply fixup before editing
            let usa_off = rd_le16(&blk, 4) as usize;
            let usa_cnt = rd_le16(&blk, 6) as usize;
            if usa_cnt > 1 && usa_off + usa_cnt * 2 <= blk.len() {
                for i in 1..usa_cnt {
                    let end = i * self.bytes_per_sector as usize;
                    if end > blk.len() {
                        break;
                    }
                    blk[end - 2] = blk[usa_off + i * 2];
                    blk[end - 1] = blk[usa_off + i * 2 + 1];
                }
            }
            let hdr = 0x18usize;
            let eoff = rd_le32(&blk, hdr) as usize;
            let used = rd_le32(&blk, hdr + 4) as usize;
            let start = hdr + eoff;
            let region_end = (hdr + used).min(blk.len());
            let mut items: Vec<Vec<u8>> = Vec::new();
            let mut term: Option<Vec<u8>> = None;
            let mut p = start;
            while p + 16 <= region_end {
                let elen = rd_le16(&blk, p + 8) as usize;
                let fl = rd_le16(&blk, p + 12);
                if elen < 16 || p + elen > blk.len() {
                    break;
                }
                let e = blk[p..p + elen].to_vec();
                if fl & 0x2 != 0 {
                    term = Some(e);
                    break;
                }
                items.push(e);
                p += elen;
            }
            let Some(term) = term else {
                off += bs;
                continue;
            };
            let new_entry = index_entry(child_ref, key, false, None);
            let term_len = term.len();
            let body_len: usize = items.iter().map(|e| e.len()).sum::<usize>() + new_entry.len() + term_len;
            if start + body_len > blk.len() {
                off += bs;
                continue;
            }
            let mut at = items.len();
            for (i, e) in items.iter().enumerate() {
                if let Some(keyb) = Self::index_entry_key(e) {
                    if self.compare_index_keys(key, keyb).is_lt() {
                        at = i;
                        break;
                    }
                }
            }
            items.insert(at, new_entry);
            let mut body: Vec<u8> = Vec::new();
            for e in &items {
                body.extend_from_slice(e);
            }
            body.extend_from_slice(&term);
            let edit_end = start + body.len();
            blk[start..edit_end].copy_from_slice(&body);
            // zero the remainder of the old region so nothing dangles
            let zero_end = (hdr + used).min(blk.len());
            if edit_end < zero_end {
                for b in &mut blk[edit_end..zero_end] {
                    *b = 0;
                }
            }
            blk[hdr + 4..hdr + 8].copy_from_slice(&((eoff + body.len()) as u32).to_le_bytes());
            // re-stamp the fixup
            if usa_cnt > 1 && usa_off + usa_cnt * 2 <= blk.len() {
                let usn = [blk[usa_off], blk[usa_off + 1]];
                for i in 1..usa_cnt {
                    let end = i * self.bytes_per_sector as usize;
                    if end > blk.len() {
                        break;
                    }
                    blk[usa_off + i * 2] = blk[end - 2];
                    blk[usa_off + i * 2 + 1] = blk[end - 1];
                    blk[end - 2..end].copy_from_slice(&usn);
                }
            }
            data[off..off + bs].copy_from_slice(&blk);
            return self.attr_write(alloc, off as u64, &blk);
        }
        Err(Error::new(
            "ntfs: directory index is full; creating entries in a new INDX block is not supported",
        ))
    }

    /// Rebuild a record's attribute region from a list of already-serialized
    /// attributes. Always regenerates the end marker and the `used` field, so a
    /// stale or half-moved chain can never survive.
    fn serialize_record(&self, head: &[u8], attrs: &[Vec<u8>]) -> Result<Vec<u8>> {
        let rs = self.mft_record_size as usize;
        let attrs_off = rd_le16(head, 20) as usize;
        if attrs_off < 0x2a || attrs_off > rs {
            return Err(Error::new("ntfs: bad attribute offset"));
        }
        let mut out = vec![0u8; rs];
        out[..attrs_off].copy_from_slice(&head[..attrs_off]);
        let mut pos = attrs_off;
        for a in attrs {
            if pos + a.len() + 8 > rs {
                return Err(Error::new("ntfs: record is too small to hold the attributes"));
            }
            out[pos..pos + a.len()].copy_from_slice(a);
            pos = (pos + a.len() + 7) & !7usize;
        }
        if pos + 8 > rs {
            return Err(Error::new("ntfs: record is too small to hold the attributes"));
        }
        out[pos..pos + 4].copy_from_slice(&ATTR_END.to_le_bytes());
        let used = pos + 8;
        out[24..28].copy_from_slice(&(used as u32).to_le_bytes());
        Ok(out)
    }

    fn write_attribute_list(&self, number: u64, head: &[u8], attrs: &[Vec<u8>]) -> Result<()> {
        let out = self.serialize_record(head, attrs)?;
        self.write_record(number, &out)
    }

    fn collect_attributes(&self, raw: &[u8]) -> Result<Vec<Vec<u8>>> {
        let dbg_no = rd_le32(raw, 44);
        let _ = dbg_no;
        let rs = self.mft_record_size as usize;
        let mut out: Vec<Vec<u8>> = Vec::new();
        let mut pos = rd_le16(raw, 20) as usize;
        while pos + 8 <= rs {
            let k = rd_le32(raw, pos);
            if k == ATTR_END {
                break;
            }
            let len = rd_le32(raw, pos + 4) as usize;
            if len < 0x18 || pos + len > rs {
                return Err(Error::new(format!(
                    "ntfs: malformed attribute chain (record {dbg_no} pos {pos:#x} kind {k:#x} len {len} head {:02x?} off {})",
                    &raw[..24],
                    rd_le16(raw, 20)
                )));
            }
            out.push(raw[pos..pos + len].to_vec());
            pos = (pos + len + 7) & !7usize;
        }
        Ok(out)
    }

    fn rewrite_attribute(&self, number: u64, kind: u32, value: &[u8]) -> Result<()> {
        let raw = self.read_mft_bytes(number)?;
        let mut attrs = self.collect_attributes(&raw)?;
        let mut found = false;
        for a in attrs.iter_mut() {
            if rd_le32(a, 0) != kind {
                continue;
            }
            let name_len = a[9] as usize;
            let name_off = rd_le16(a, 10) as usize;
            let name_bytes = if name_len > 0 && name_off + name_len * 2 <= a.len() {
                a[name_off..name_off + name_len * 2].to_vec()
            } else {
                Vec::new()
            };
            let value_off = 24 + name_bytes.len();
            let total = (value_off + value.len() + 7) & !7usize;
            let mut head = a[..24].to_vec();
            head[8] = 0;
            head[4..8].copy_from_slice(&(total as u32).to_le_bytes());
            head[10..12].copy_from_slice(&24u16.to_le_bytes());
            head[16..20].copy_from_slice(&(value.len() as u32).to_le_bytes());
            head[20..22].copy_from_slice(&(value_off as u16).to_le_bytes());
            head[22] = 0;
            head[23] = 0;
            let mut rebuilt = head;
            rebuilt.extend_from_slice(&name_bytes);
            rebuilt.extend_from_slice(value);
            rebuilt.resize(total, 0);
            *a = rebuilt;
            found = true;
            break;
        }
        if !found {
            return Err(Error::new(format!(
                "ntfs: attribute {kind:#x} not found in record {number}"
            )));
        }
        self.write_attribute_list(number, &raw, &attrs)
    }

    fn parent_of(&self, rec: &Record) -> Option<u64> {
        for a in &rec.attrs {
            if a.kind == ATTR_FILE_NAME && a.value.len() >= 8 {
                return Some(rd_le64(&a.value, 0) & 0x0000_ffff_ffff_ffff);
            }
        }
        None
    }

    fn record_seq(&self, number: u64) -> u16 {
        self.read_mft_bytes(number)
            .map(|r| rd_le16(&r, 16))
            .unwrap_or(0)
    }

    fn split(path: &str) -> (String, String) {
        let p = path.trim_end_matches('/');
        match p.rfind('/') {
            Some(0) | None => ("/".to_string(), p.trim_start_matches('/').to_string()),
            Some(i) => (p[..i].to_string(), p[i + 1..].to_string()),
        }
    }

    fn find_child(&self, dir: &Record, name: &str) -> Result<Option<u64>> {
        for it in self.dir_items(dir)? {
            if self.names_equal(&it.name, name) {
                return Ok(Some(it.mft_ref));
            }
        }
        Ok(None)
    }


    fn compare_index_keys(&self, a: &[u8], b: &[u8]) -> std::cmp::Ordering {
        compare_index_keys_with_upcase(&self.upcase, a, b)
    }

    /// The directory's actual index block size comes from its $INDEX_ROOT
    /// header (offset 8); fall back to the boot-sector value if malformed.
    fn effective_index_block_size(&self, rec: &Record) -> usize {
        let bps = self.bytes_per_sector as usize;
        if let Some(a) = rec.attrs.iter().find(|a| a.kind == ATTR_INDEX_ROOT) {
            if a.value.len() >= 12 {
                let bs = rd_le32(&a.value, 8) as usize;
                if bs >= bps && bs.is_power_of_two() && bs % bps == 0 {
                    return bs;
                }
            }
        }
        self.index_block_size as usize
    }

    /// Collect every real index entry (file_ref, $FILE_NAME key) from a
    /// directory's resident $INDEX_ROOT and all $INDEX_ALLOCATION INDX blocks.
    fn flatten_dir_entries(&self, dir: &Record) -> Result<Vec<(u64, Vec<u8>)>> {
        let mut out: Vec<(u64, Vec<u8>)> = Vec::new();
        let mut seen: std::collections::HashSet<(u64, Vec<u8>)> = std::collections::HashSet::new();
        let root = dir
            .attrs
            .iter()
            .find(|a| a.kind == ATTR_INDEX_ROOT)
            .ok_or_else(|| Error::new("ntfs: directory has no $INDEX_ROOT"))?;
        let val = &root.value;
        if val.len() >= 48 {
            let eoff = rd_le32(val, 16) as usize;
            let used = rd_le32(val, 20) as usize;
            let start = 16usize.saturating_add(eoff);
            let end = (16usize.saturating_add(used)).min(val.len());
            let mut p = start;
            while p + 16 <= end {
                let elen = rd_le16(val, p + 8) as usize;
                let klen = rd_le16(val, p + 10) as usize;
                let flags = rd_le16(val, p + 12);
                if elen < 16 || p + elen > val.len() {
                    break;
                }
                if flags & 0x2 != 0 {
                    break;
                }
                if klen >= 66 && 16 + klen <= elen {
                    let file_ref = rd_le64(val, p);
                    let key = val[p + 16..p + 16 + klen].to_vec();
                    if seen.insert((file_ref, key.clone())) {
                        out.push((file_ref, key));
                    }
                }
                p += elen;
            }
        }
        if let Some(alloc) = dir.attrs.iter().find(|a| a.kind == ATTR_INDEX_ALLOCATION) {
            let data = self.attr_bytes(alloc)?;
            let bs = self.effective_index_block_size(dir);
            let block = self.bytes_per_sector as usize;
            let mut off = 0usize;
            while bs >= 0x40 && off + bs <= data.len() {
                let mut blk = data[off..off + bs].to_vec();
                if &blk[0..4] == b"INDX" {
                    let usa_off = rd_le16(&blk, 4) as usize;
                    let usa_cnt = rd_le16(&blk, 6) as usize;
                    if usa_cnt > 0 && usa_off + usa_cnt * 2 <= blk.len() {
                        for i in 1..usa_cnt {
                            let end = i * block;
                            if end > blk.len() {
                                break;
                            }
                            blk[end - 2] = blk[usa_off + i * 2];
                            blk[end - 1] = blk[usa_off + i * 2 + 1];
                        }
                    }
                    let eoff = rd_le32(&blk, 0x18) as usize;
                    let used = rd_le32(&blk, 0x1c) as usize;
                    let start = 0x18usize.saturating_add(eoff);
                    let end = (0x18usize.saturating_add(used)).min(blk.len());
                    let mut p = start;
                    while p + 16 <= end {
                        let elen = rd_le16(&blk, p + 8) as usize;
                        let klen = rd_le16(&blk, p + 10) as usize;
                        let flags = rd_le16(&blk, p + 12);
                        if elen < 16 || p + elen > blk.len() {
                            break;
                        }
                        if flags & 0x2 != 0 {
                            break;
                        }
                        if klen >= 66 && 16 + klen <= elen {
                            let file_ref = rd_le64(&blk, p);
                            let key = blk[p + 16..p + 16 + klen].to_vec();
                            if seen.insert((file_ref, key.clone())) {
                                out.push((file_ref, key));
                            }
                        }
                        p += elen;
                    }
                }
                off += bs;
            }
        }
        Ok(out)
    }

    fn entry_len(key_len: usize, with_subnode: bool) -> usize {
        let total = 16 + key_len + if with_subnode { 8 } else { 0 };
        (total + 7) & !7usize
    }

    /// Rebuild a directory's index from a flat, sorted list of entries.
    /// Keeps the existing $INDEX_ALLOCATION cluster set when present and
    /// writes a valid depth-1 tree: leaf blocks under root separator entries.
    fn rebuild_dir_index(&self, dir_number: u64, entries: &[(u64, Vec<u8>)]) -> Result<()> {
        let dir = self.record(dir_number)?;
        let mut entries = entries.to_vec();
        entries.sort_by(|a, b| self.compare_index_keys(&a.1, &b.1));
        let root_attr = dir
            .attrs
            .iter()
            .find(|a| a.kind == ATTR_INDEX_ROOT)
            .ok_or_else(|| Error::new("ntfs: directory has no $INDEX_ROOT"))?;
        let old_root_val = root_attr.value.clone();
        if old_root_val.len() < 32 {
            return Err(Error::new("ntfs: malformed $INDEX_ROOT"));
        }
        let entry_off = rd_le32(&old_root_val, 16) as usize;
        if entry_off < 8 {
            return Err(Error::new("ntfs: malformed $INDEX_ROOT entry offset"));
        }
        let has_alloc = dir.attrs.iter().any(|a| a.kind == ATTR_INDEX_ALLOCATION);
        if !has_alloc {
            // everything must fit in the resident root (plus any free MFT space)
            let mut body: Vec<u8> = Vec::new();
            for (fr, key) in &entries {
                body.extend_from_slice(&index_entry(*fr, key, false, None));
            }
            body.extend_from_slice(&index_entry(0, &[], true, None));
            let raw_now = self.read_mft_bytes(dir_number)?;
            let used_now = rd_le32(&raw_now, 24) as usize;
            let rs = self.mft_record_size as usize;
            const RESERVE: usize = 128;
            let cap = old_root_val.len() + rs.saturating_sub(used_now + RESERVE);
            let need = 16 + entry_off + body.len();
            if need > cap {
                return Err(Error::new(
                    "ntfs: directory index is full and has no $INDEX_ALLOCATION",
                ));
            }
            let mut val = old_root_val[..32].to_vec();
            val.resize(16 + entry_off, 0);
            let used = entry_off + body.len();
            val[20..24].copy_from_slice(&(used as u32).to_le_bytes());
            val[24..28].copy_from_slice(&(used as u32).to_le_bytes());
            val[28..32].copy_from_slice(&0u32.to_le_bytes());
            val.extend_from_slice(&body);
            val.truncate(16 + used);
            return self.rewrite_attribute(dir_number, ATTR_INDEX_ROOT, &val);
        }
        // Reuse the existing $INDEX_ALLOCATION space.
        let alloc = dir
            .attrs
            .iter()
            .find(|a| a.kind == ATTR_INDEX_ALLOCATION)
            .cloned()
            .ok_or_else(|| Error::new("ntfs: missing $INDEX_ALLOCATION"))?;
        let mut data = self.attr_allocated_bytes(&alloc)?;
        let bps = self.bytes_per_sector as usize;
        let cs = self.cluster_size as usize;
        // The index block size lives in $INDEX_ROOT (offset 8); it may be
        // smaller than the cluster size (e.g. 4 KiB blocks on a 64 KiB cluster
        // volume). In that case INDEX_BLOCK VCNs are counted in sectors, not
        // clusters (ntfs-3g: vcn_size_bits = sector bits when cluster > block).
        let root_bs = rd_le32(&old_root_val, 8) as usize;
        let bs = if root_bs >= bps && root_bs.is_power_of_two() {
            root_bs
        } else {
            self.index_block_size as usize
        };
        if bs < bps || bs % bps != 0 {
            return Err(Error::new("ntfs: bad index block size"));
        }
        let vcn_unit = if cs <= bs { cs } else { bps };
        if vcn_unit == 0 || bs % vcn_unit != 0 {
            return Err(Error::new("ntfs: index block size is not aligned"));
        }
        let vcn_step = (bs / vcn_unit) as u64;
        let max_blocks = data.len() / bs;
        if max_blocks == 0 {
            return Err(Error::new("ntfs: empty $INDEX_ALLOCATION"));
        }
        let usa_off = 0x28usize;
        let usa_cnt = bs / bps + 1;
        let blk_eoff = ((usa_off + usa_cnt * 2 + 7) & !7usize) - 0x18;
        if blk_eoff + 0x18 + 16 > bs {
            return Err(Error::new("ntfs: index block is too small"));
        }
        let leaf_cap = bs.saturating_sub(0x18 + blk_eoff + 16);
        // Pack sorted entries greedily into leaf blocks; entries between two
        // leaves become root separator entries whose subnode points at the
        // preceding leaf.
        let mut leaves: Vec<Vec<(u64, Vec<u8>)>> = Vec::new();
        let mut root_entries: Vec<((u64, Vec<u8>), u64)> = Vec::new();
        let mut idx = 0usize;
        while idx < entries.len() || leaves.is_empty() {
            let mut leaf: Vec<(u64, Vec<u8>)> = Vec::new();
            let mut used_bytes = 0usize;
            while idx < entries.len() {
                let (fr, key) = &entries[idx];
                let elen = Self::entry_len(key.len(), false);
                if used_bytes + elen > leaf_cap && !leaf.is_empty() {
                    break;
                }
                if used_bytes + elen > leaf_cap {
                    return Err(Error::new("ntfs: directory entry does not fit in an INDX block"));
                }
                leaf.push((*fr, key.clone()));
                used_bytes += elen;
                idx += 1;
            }
            let leaf_no = leaves.len();
            leaves.push(leaf);
            if idx >= entries.len() {
                break;
            }
            // Put the next entry in the root as a separator; its subnode is
            // the leaf we just completed.
            if leaves.len() >= max_blocks {
                return Err(Error::new(
                    "ntfs: directory index needs more INDX blocks than allocated",
                ));
            }
            root_entries.push((entries[idx].clone(), (leaf_no as u64) * vcn_step));
            idx += 1;
        }
        if leaves.len() > max_blocks {
            return Err(Error::new(
                "ntfs: directory index needs more INDX blocks than allocated",
            ));
        }
        // Build root body and check it fits the MFT record free space.
        let mut root_body: Vec<u8> = Vec::new();
        for ((fr, key), vcn) in &root_entries {
            root_body.extend_from_slice(&index_entry(*fr, key, false, Some(*vcn)));
        }
        let last_vcn = ((leaves.len() - 1) as u64) * vcn_step;
        root_body.extend_from_slice(&index_entry(0, &[], true, Some(last_vcn)));
        let raw_now = self.read_mft_bytes(dir_number)?;
        let used_now = rd_le32(&raw_now, 24) as usize;
        let rs = self.mft_record_size as usize;
        const RESERVE: usize = 128;
        let cap = old_root_val.len() + rs.saturating_sub(used_now + RESERVE);
        let need = 16 + entry_off + root_body.len();
        if need > cap {
            return Err(Error::new("ntfs: rebuilt $INDEX_ROOT does not fit in record"));
        }
        // Write INDX blocks (fixed-up on disk).
        for (block_no, leaf) in leaves.iter().enumerate() {
            let mut blk = vec![0u8; bs];
            blk[0..4].copy_from_slice(b"INDX");
            blk[4..6].copy_from_slice(&(usa_off as u16).to_le_bytes());
            blk[6..8].copy_from_slice(&(usa_cnt as u16).to_le_bytes());
            blk[0x10..0x18].copy_from_slice(&((block_no as u64 * vcn_step).to_le_bytes()));
            let mut body: Vec<u8> = Vec::new();
            for (fr, key) in leaf {
                body.extend_from_slice(&index_entry(*fr, key, false, None));
            }
            body.extend_from_slice(&index_entry(0, &[], true, None));
            let start = 0x18 + blk_eoff;
            let used = blk_eoff + body.len();
            blk[0x18..0x1c].copy_from_slice(&(blk_eoff as u32).to_le_bytes());
            blk[0x1c..0x20].copy_from_slice(&(used as u32).to_le_bytes());
            blk[0x20..0x24].copy_from_slice(&((bs - 0x18) as u32).to_le_bytes());
            blk[0x24..0x28].copy_from_slice(&0u32.to_le_bytes());
            blk[start..start + body.len()].copy_from_slice(&body);
            let usn = [0x01u8, 0x00];
            blk[usa_off..usa_off + 2].copy_from_slice(&usn);
            for i in 1..usa_cnt {
                let end = i * bps;
                if end > blk.len() {
                    break;
                }
                blk[usa_off + i * 2] = blk[end - 2];
                blk[usa_off + i * 2 + 1] = blk[end - 1];
                blk[end - 2..end].copy_from_slice(&usn);
            }
            let off = block_no * bs;
            data[off..off + bs].copy_from_slice(&blk);
        }
        // Zero unused blocks and update the named $BITMAP attribute.
        for block_no in leaves.len()..max_blocks {
            let off = block_no * bs;
            for b in &mut data[off..off + bs] {
                *b = 0;
            }
        }
        self.attr_write(&alloc, 0, &data)?;
        if let Some(bmp) = dir.attrs.iter().find(|a| a.kind == 0xb0) {
            let mut bm = bmp.value.clone();
            let need_b = (max_blocks + 7) / 8;
            if bm.len() < need_b {
                bm.resize(need_b, 0);
            }
            for b in bm.iter_mut() {
                *b = 0;
            }
            for i in 0..leaves.len() {
                if i / 8 < bm.len() {
                    bm[i / 8] |= 1 << (i % 8);
                }
            }
            self.rewrite_attribute(dir_number, 0xb0, &bm)?;
        }
        // Write the root with separator entries and END subnode pointer.
        let mut val = old_root_val[..32].to_vec();
        val.resize(16 + entry_off, 0);
        let used = entry_off + root_body.len();
        val[20..24].copy_from_slice(&(used as u32).to_le_bytes());
        val[24..28].copy_from_slice(&(used as u32).to_le_bytes());
        val[28..32].copy_from_slice(&1u32.to_le_bytes());
        val.extend_from_slice(&root_body);
        val.truncate(16 + used);
        let used_real = leaves.len() as u64 * bs as u64;
        if alloc.real_size != used_real {
            self.set_nonresident_real_size(dir_number, ATTR_INDEX_ALLOCATION, "$I30", used_real)?;
        }
        self.rewrite_attribute(dir_number, ATTR_INDEX_ROOT, &val)
    }

    fn dir_entries_without_link(
        &self,
        dir: &Record,
        child_no: u64,
        name: &str,
    ) -> Result<Vec<(u64, Vec<u8>)>> {
        let mut entries = self.flatten_dir_entries(dir)?;
        entries.retain(|(fr, key)| {
            !((fr & 0x0000_ffff_ffff_ffff) == child_no
                && self.names_equal(&Self::key_name(key), name))
        });
        Ok(entries)
    }

    fn key_name(key: &[u8]) -> String {
        if key.len() < 66 {
            return String::new();
        }
        let nl = key[64] as usize;
        if 66 + nl * 2 > key.len() {
            return String::new();
        }
        utf16_name(&key[66..66 + nl * 2])
    }

    /// Number of directory names/links referencing an MFT record. The MFT
    /// header link_count is authoritative; multiple non-DOS $FILE_NAME
    /// attributes are also treated as hard links (namespace 2 is the optional
    /// DOS 8.3 companion name of the same link).
    fn record_link_count(&self, number: u64, rec: &Record) -> Result<u32> {
        let raw = self.read_mft_bytes(number)?;
        let links = rd_le16(&raw, 18) as u32;
        let names = rec
            .attrs
            .iter()
            .filter(|a| {
                a.kind == ATTR_FILE_NAME && a.value.len() >= 66 && a.value[65] != 2
            })
            .count() as u32;
        Ok(links.max(names))
    }

    fn free_record_runs(&self, rec: &Record) -> Result<()> {
        let mut clusters: Vec<u64> = Vec::new();
        for a in &rec.attrs {
            if !a.non_resident {
                continue;
            }
            clusters.extend(clusters_from_runs(&a.runs));
        }
        if !clusters.is_empty() {
            self.free_clusters(&clusters)?;
        }
        Ok(())
    }

    fn free_mft_record(&self, number: u64) -> Result<()> {
        let (_rec, a) = self.mft_bitmap_attr()?;
        if a.non_resident {
            let mut bmp = self.attr_bytes(&a)?;
            let byte = (number / 8) as usize;
            if byte < bmp.len() {
                bmp[byte] &= !(1 << (number % 8));
                self.attr_write(&a, 0, &bmp)?;
            }
        } else {
            let mut raw = self.read_mft_bytes(MFT_RECORD_BITMAP)?;
            let base = self.resident_value_offset(&raw, MFT_BITMAP_ATTR)?;
            let byte = (number / 8) as usize;
            raw[base + byte] &= !(1 << (number % 8));
            self.write_record(MFT_RECORD_BITMAP, &raw)?;
        }
        Ok(())
    }

    fn clear_mft_record_inuse(&self, number: u64) -> Result<()> {
        let mut raw = self.read_mft_bytes(number)?;
        let flags = rd_le16(&raw, 22);
        raw[22..24].copy_from_slice(&(flags & !1u16).to_le_bytes());
        raw[18..20].copy_from_slice(&0u16.to_le_bytes());
        self.write_record(number, &raw)?;
        self.free_mft_record(number)
    }

    fn resident_value(a: &[u8]) -> Option<&[u8]> {
        if a.len() < 24 || a[8] != 0 {
            return None;
        }
        let vlen = rd_le32(a, 16) as usize;
        let voff = rd_le16(a, 20) as usize;
        if voff + vlen <= a.len() {
            Some(&a[voff..voff + vlen])
        } else {
            None
        }
    }

    fn file_name_attr_info(&self, a: &[u8]) -> Option<(u64, String, u8)> {
        if rd_le32(a, 0) != ATTR_FILE_NAME {
            return None;
        }
        let key = Self::resident_value(a)?;
        if key.len() < 66 {
            return None;
        }
        let parent = rd_le64(key, 0) & 0x0000_ffff_ffff_ffff;
        let nl = key[64] as usize;
        if 66 + nl * 2 > key.len() {
            return None;
        }
        Some((parent, utf16_name(&key[66..66 + nl * 2]), key[65]))
    }

    /// Patch $STANDARD_INFORMATION and every $FILE_NAME attribute in an
    /// attribute list, returning the (parent, name, key) triples whose
    /// directory index entries must be refreshed.
    fn patch_metadata_attrs(
        &self,
        attrs: &mut [Vec<u8>],
        is_dir: bool,
        size: Option<u64>,
        alloc: Option<u64>,
        mtime_ft: Option<u64>,
    ) -> Result<Vec<(u64, String, Vec<u8>)>> {
        let t = mtime_ft.unwrap_or_else(now_filetime);
        let has_reparse = attrs.iter().any(|a| rd_le32(a, 0) == ATTR_REPARSE);
        let mut sparse = false;
        for a in attrs.iter() {
            if rd_le32(a, 0) == ATTR_DATA && a[8] != 0 && a.len() >= 34 && Self::raw_attr_name(a).is_empty() {
                let run_off = rd_le16(a, 32) as usize;
                if run_off < a.len() && parse_runlist(&a[run_off..]).iter().any(|(l, _)| *l == u64::MAX) {
                    sparse = true;
                }
            }
        }
        let has_comp_or_enc = attrs.iter().any(|a| {
            a.len() >= 14
                && rd_le32(a, 0) == ATTR_DATA
                && (rd_le16(a, 12) & (FLAG_COMPRESSED | FLAG_ENCRYPTED)) != 0
        });
        let mut low = if is_dir { FILE_ATTR_DIRECTORY } else { FILE_ATTR_ARCHIVE };
        if has_reparse {
            low |= FILE_ATTR_REPARSE;
        }
        if sparse {
            low |= FILE_ATTR_SPARSE;
        }
        let mut links: Vec<(u64, String, Vec<u8>)> = Vec::new();
        for a in attrs.iter_mut() {
            let kind = rd_le32(a, 0);
            if kind == ATTR_STANDARD_INFO {
                if a.len() < 24 || a[8] != 0 {
                    continue;
                }
                let voff = rd_le16(a, 20) as usize;
                let vlen = rd_le32(a, 16) as usize;
                if vlen >= 36 && voff + 36 <= a.len() {
                    let old = rd_le32(a, voff + 32);
                    let mut nf = (old
                        & !(FILE_ATTR_ARCHIVE
                            | FILE_ATTR_DIRECTORY
                            | FILE_ATTR_SPARSE
                            | FILE_ATTR_REPARSE))
                        | low;
                    if has_comp_or_enc {
                        nf |= old & (0x800 | 0x4000);
                    } else {
                        nf &= !(0x800 | 0x4000);
                    }
                    // Keep creation time, update both alteration (mtime) and
                    // MFT change time.
                    a[voff + 8..voff + 16].copy_from_slice(&t.to_le_bytes());
                    a[voff + 16..voff + 24].copy_from_slice(&t.to_le_bytes());
                    a[voff + 32..voff + 36].copy_from_slice(&nf.to_le_bytes());
                }
            } else if kind == ATTR_FILE_NAME {
                if a.len() < 24 || a[8] != 0 {
                    continue;
                }
                let voff = rd_le16(a, 20) as usize;
                let vlen = rd_le32(a, 16) as usize;
                if vlen < 66 || voff + vlen > a.len() {
                    continue;
                }
                let key = &mut a[voff..voff + vlen];
                key[16..24].copy_from_slice(&t.to_le_bytes());
                key[24..32].copy_from_slice(&t.to_le_bytes());
                if let Some(s) = size {
                    key[48..56].copy_from_slice(&s.to_le_bytes());
                }
                if let Some(al) = alloc {
                    key[40..48].copy_from_slice(&al.to_le_bytes());
                }
                let oldf = rd_le32(key, 56);
                let mut fn_low = low;
                if is_dir {
                    // NTFS marks directory names (and index keys) with the
                    // I30_INDEX_PRESENT bit in addition to DIRECTORY.
                    fn_low |= 0x1000_0000;
                }
                let newf = (oldf & 0xffff_0000) | fn_low;
                key[56..60].copy_from_slice(&newf.to_le_bytes());
                let p = rd_le64(key, 0) & 0x0000_ffff_ffff_ffff;
                let nl = key[64] as usize;
                if 66 + nl * 2 <= key.len() {
                    let nm = utf16_name(&key[66..66 + nl * 2]);
                    links.push((p, nm, key[..66 + nl * 2].to_vec()));
                }
            }
        }
        Ok(links)
    }

    fn replace_dir_entry_key(
        &self,
        dir_number: u64,
        child_no: u64,
        name: &str,
        new_key: &[u8],
    ) -> Result<()> {
        if dir_number == 0 || dir_number == child_no {
            return Ok(());
        }
        let dir = self.record(dir_number)?;
        let mut entries = self.flatten_dir_entries(&dir)?;
        let mut changed = false;
        for (fr, key) in entries.iter_mut() {
            if (*fr & 0x0000_ffff_ffff_ffff) == child_no
                && self.names_equal(&Self::key_name(key), name)
            {
                *key = new_key.to_vec();
                changed = true;
            }
        }
        if changed {
            self.rebuild_dir_index(dir_number, &entries)?;
        }
        Ok(())
    }

    fn refresh_record_metadata(
        &self,
        number: u64,
        size: Option<u64>,
        alloc: Option<u64>,
        mtime_ft: Option<u64>,
    ) -> Result<()> {
        let raw = self.read_mft_bytes(number)?;
        let mut attrs = self.collect_attributes(&raw)?;
        let is_dir = rd_le16(&raw, 22) & 0x2 != 0;
        let links = self.patch_metadata_attrs(&mut attrs, is_dir, size, alloc, mtime_ft)?;
        self.write_attribute_list(number, &raw, &attrs)?;
        let mut first_err: Option<Error> = None;
        for (p, n, k) in links {
            if p != 0 && p != number {
                if let Err(e) = self.replace_dir_entry_key(p, number, &n, &k) {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        if let Some(e) = first_err {
            return Err(e);
        }
        Ok(())
    }

    fn upsert_data_attr(&self, attrs: &mut Vec<Vec<u8>>, stream: &str, attr: Vec<u8>) {
        if let Some(i) = attrs
            .iter()
            .position(|a| self.raw_attr_matches(a, ATTR_DATA, stream))
        {
            attrs[i] = attr;
        } else {
            let at = Self::attr_insert_pos(attrs, ATTR_DATA);
            attrs.insert(at, attr);
        }
    }

    /// Write an entire stream (the default stream when `stream` is empty),
    /// preserving alternate streams and hard links on the same record.
    fn write_stream_data(
        &self,
        number: u64,
        stream: &str,
        data: &[u8],
        touch_file: bool,
        clear_reparse: bool,
    ) -> Result<()> {
        let raw = self.read_mft_bytes(number)?;
        let attrs0 = self.collect_attributes(&raw)?;
        let mut old_free: Vec<u64> = Vec::new();
        if let Some(old) = attrs0
            .iter()
            .find(|a| self.raw_attr_matches(a, ATTR_DATA, stream))
        {
            let aflags = rd_le16(old, 12);
            if aflags & FLAG_ENCRYPTED != 0 {
                return Err(Error::new(
                    "ntfs: this stream is EFS-encrypted; writing needs the user's EFS key",
                ));
            }
            if old[8] != 0 {
                let run_off = rd_le16(old, 32) as usize;
                if run_off < old.len() {
                    old_free.extend(clusters_from_runs(&parse_runlist(&old[run_off..])));
                }
            }
        }
        let mut base_attrs = attrs0.clone();
        if clear_reparse {
            for a in attrs0.iter().filter(|a| rd_le32(a, 0) == ATTR_REPARSE) {
                if a[8] != 0 {
                    let run_off = rd_le16(a, 32) as usize;
                    if run_off < a.len() {
                        old_free.extend(clusters_from_runs(&parse_runlist(&a[run_off..])));
                    }
                }
            }
            base_attrs.retain(|a| rd_le32(a, 0) != ATTR_REPARSE);
        }
        let nm = if stream.is_empty() { None } else { Some(stream) };
        let mut chosen: Option<(Vec<Vec<u8>>, Vec<(u64, String, Vec<u8>)>)> = None;
        if data.len() <= 700 {
            let cand = self.resident_attr(ATTR_DATA, data, nm);
            let mut attrs = base_attrs.clone();
            self.upsert_data_attr(&mut attrs, stream, cand);
            let links = if touch_file {
                self.patch_metadata_attrs(
                    &mut attrs,
                    false,
                    Some(data.len() as u64),
                    Some(data.len() as u64),
                    None,
                )?
            } else {
                Vec::new()
            };
            if self.serialize_record(&raw, &attrs).is_ok() {
                chosen = Some((attrs, links));
            }
        }
        if chosen.is_none() {
            let (cand, new_clusters) = self.build_data_attr_named(stream, data, true)?;
            let alloc = new_clusters.len() as u64 * self.cluster_size as u64;
            let mut attrs = base_attrs;
            self.upsert_data_attr(&mut attrs, stream, cand);
            let links = if touch_file {
                match self.patch_metadata_attrs(
                    &mut attrs,
                    false,
                    Some(data.len() as u64),
                    Some(alloc),
                    None,
                ) {
                    Ok(l) => l,
                    Err(e) => {
                        self.free_clusters(&new_clusters)?;
                        return Err(e);
                    }
                }
            } else {
                Vec::new()
            };
            if let Err(e) = self.serialize_record(&raw, &attrs) {
                self.free_clusters(&new_clusters)?;
                return Err(e);
            }
            chosen = Some((attrs, links));
        }
        let (attrs, links) = chosen.unwrap();
        let out = self.serialize_record(&raw, &attrs)?;
        self.write_record(number, &out)?;
        let mut first_err: Option<Error> = None;
        for (p, n, k) in links {
            if p != 0 && p != number {
                if let Err(e) = self.replace_dir_entry_key(p, number, &n, &k) {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        if !old_free.is_empty() {
            self.free_clusters(&old_free)?;
        }
        if let Some(e) = first_err {
            return Err(e);
        }
        Ok(())
    }

    fn truncate_stream_impl(
        &self,
        number: u64,
        stream: &str,
        new_size: u64,
        touch_file: bool,
    ) -> Result<()> {
        let raw = self.read_mft_bytes(number)?;
        if rd_le16(&raw, 22) & 0x2 != 0 {
            return Err(Error::new("ntfs: truncate: is a directory"));
        }
        let mut attrs = self.collect_attributes(&raw)?;
        if !attrs
            .iter()
            .any(|a| self.raw_attr_matches(a, ATTR_DATA, stream))
        {
            if stream.is_empty() && touch_file {
                let at = Self::attr_insert_pos(&attrs, ATTR_DATA);
                attrs.insert(at, self.resident_attr(ATTR_DATA, &[], None));
            } else {
                return Err(Error::new(format!("ntfs: stream {stream:?} not found")));
            }
        }
        let rec = self.record(number)?;
        let a = rec
            .attrs
            .iter()
            .find(|a| a.kind == ATTR_DATA && self.names_equal(&a.name, stream))
            .cloned()
            .ok_or_else(|| Error::new(format!("ntfs: stream {stream:?} not found")))?;
        if a.flags & FLAG_ENCRYPTED != 0 {
            return Err(Error::new(
                "ntfs: this stream is EFS-encrypted; truncating needs the user's EFS key",
            ));
        }
        if a.flags & FLAG_COMPRESSED != 0 {
            return Err(Error::new(
                "ntfs: truncating a compressed stream is not supported; rewrite it with write_file",
            ));
        }
        let cs = self.cluster_size as u64;
        let old_size = a.real_size;
        let old_clusters = if a.non_resident {
            clusters_from_runs(&a.runs)
        } else {
            Vec::new()
        };
        let mut freed: Vec<u64> = Vec::new();
        let nm = if stream.is_empty() { None } else { Some(stream) };
        let (new_attr, alloc_size) = if new_size == 0 {
            if a.non_resident {
                freed = old_clusters.clone();
            }
            (self.resident_attr(ATTR_DATA, &[], nm), 0u64)
        } else if !a.non_resident {
            if new_size <= 700 {
                let mut v = a.value.clone();
                if new_size as usize > v.len() {
                    v.resize(new_size as usize, 0);
                } else {
                    v.truncate(new_size as usize);
                }
                (self.resident_attr(ATTR_DATA, &v, nm), new_size)
            } else {
                let old_len = a.value.len() as u64;
                let phys_needed = (old_len + cs - 1) / cs;
                let total_needed = (new_size + cs - 1) / cs;
                let clusters = if phys_needed > 0 {
                    self.alloc_clusters(phys_needed)?
                } else {
                    Vec::new()
                };
                for (i, &c) in clusters.iter().enumerate() {
                    let mut buf = vec![0u8; cs as usize];
                    let start = i * cs as usize;
                    let end = (start + cs as usize).min(a.value.len());
                    if start < end {
                        buf[..end - start].copy_from_slice(&a.value[start..end]);
                    }
                    if let Err(e) = self.dev.write_at(&buf, self.lcn_to_offset(c)) {
                        let _ = self.free_clusters(&clusters);
                        return Err(e);
                    }
                }
                let runs = append_sparse_runs(
                    &runs_from_clusters(&clusters),
                    total_needed.saturating_sub(phys_needed),
                );
                let attr = self.build_nonresident_attr(ATTR_DATA, nm, &runs, new_size, 0, 0);
                (attr, clusters.len() as u64 * cs)
            }
        } else {
            let old_total = runs_total_count(&a.runs);
            if new_size >= old_size {
                let total_needed = (new_size + cs - 1) / cs;
                let runs = if total_needed > old_total {
                    append_sparse_runs(&a.runs, total_needed - old_total)
                } else {
                    a.runs.clone()
                };
                if new_size > old_size && old_size % cs != 0 {
                    // Expose zero bytes after the old end of file: up to the
                    // end of the old cluster, including when the extension
                    // crosses into new (sparse) clusters.
                    let vcn = old_size / cs;
                    if let Some(lcn) = self.cluster_at(&a, vcn) {
                        let start_in = (old_size % cs) as usize;
                        let end_in = if vcn == (new_size - 1) / cs {
                            ((new_size - 1) % cs + 1) as usize
                        } else {
                            cs as usize
                        };
                        if end_in > start_in {
                            let z = vec![0u8; end_in - start_in];
                            self.dev
                                .write_at(&z, self.lcn_to_offset(lcn) + start_in as u64)?;
                        }
                    }
                }
                let alloc = runs_physical_count(&runs) * cs;
                let attr = self.build_nonresident_attr(ATTR_DATA, nm, &runs, new_size, 0, 0);
                (attr, alloc)
            } else {
                let total_needed = (new_size + cs - 1) / cs;
                let (runs, freed_cl) = trim_sparse_tail(&a.runs, total_needed);
                freed = freed_cl;
                if new_size % cs != 0 {
                    let vcn = new_size / cs;
                    if let Some(lcn) = self.cluster_at(&a, vcn) {
                        let start_in = (new_size % cs) as usize;
                        let z = vec![0u8; cs as usize - start_in];
                        self.dev
                            .write_at(&z, self.lcn_to_offset(lcn) + start_in as u64)?;
                    }
                }
                let alloc = runs_physical_count(&runs) * cs;
                let attr = self.build_nonresident_attr(ATTR_DATA, nm, &runs, new_size, 0, 0);
                (attr, alloc)
            }
        };
        let idx = attrs
            .iter()
            .position(|x| self.raw_attr_matches(x, ATTR_DATA, stream))
            .ok_or_else(|| Error::new("ntfs: stream attribute disappeared"))?;
        attrs[idx] = new_attr;
        let mut links = Vec::new();
        if touch_file {
            links = self.patch_metadata_attrs(
                &mut attrs,
                false,
                Some(new_size),
                Some(alloc_size),
                None,
            )?;
        }
        let out = self.serialize_record(&raw, &attrs)?;
        self.write_record(number, &out)?;
        let mut first_err: Option<Error> = None;
        for (p, n, k) in links {
            if p != 0 && p != number {
                if let Err(e) = self.replace_dir_entry_key(p, number, &n, &k) {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        if !freed.is_empty() {
            self.free_clusters(&freed)?;
        }
        if let Some(e) = first_err {
            return Err(e);
        }
        Ok(())
    }

    /// Remove one directory link. For a hard-linked file this removes only
    /// that link and its $FILE_NAME attribute; the record and data survive
    /// until the final link is removed.
    fn remove_child_entry(&self, parent: &Record, name: &str, already_in_parent: bool) -> Result<()> {
        let child = self
            .find_child(parent, name)?
            .ok_or_else(|| Error::new(format!("ntfs: {name}: no such file or directory")))?;
        let rec = self.record(child)?;
        if rec.is_dir {
            let items = self.dir_items(&rec)?;
            if items.iter().any(|it| it.name != ".") {
                return Err(Error::new(format!("ntfs: {name}: directory not empty")));
            }
        }
        let is_dir = rec.is_dir;
        let links = if is_dir {
            1
        } else {
            self.record_link_count(child, &rec)?
        };
        if already_in_parent {
            let entries = self.dir_entries_without_link(parent, child, name)?;
            self.rebuild_dir_index(parent.number, &entries)?;
        }
        if !is_dir && links > 1 {
            let raw = self.read_mft_bytes(child)?;
            let mut attrs = self.collect_attributes(&raw)?;
            let before = attrs.len();
            attrs.retain(|a| {
                if let Some((p, n, _ns)) = self.file_name_attr_info(a) {
                    !(p == parent.number && self.names_equal(&n, name))
                } else {
                    true
                }
            });
            if attrs.len() == before {
                return Err(Error::new(format!(
                    "ntfs: $FILE_NAME attribute for link {name:?} not found"
                )));
            }
            let remaining = attrs
                .iter()
                .filter(|a| {
                    matches!(self.file_name_attr_info(a), Some((_, _, ns)) if ns != 2)
                })
                .count() as u16;
            let mut head = raw.clone();
            head[18..20].copy_from_slice(&remaining.max(1).to_le_bytes());
            self.write_attribute_list(child, &head, &attrs)?;
        } else {
            self.free_record_runs(&rec)?;
            self.clear_mft_record_inuse(child)?;
        }
        Ok(())
    }

    /// Rewrite the $FILE_NAME attribute identifying one link (by old parent
    /// and old name), returning the dictionary key for its new directory entry.
    fn rewrite_file_name_link(
        &self,
        number: u64,
        old_parent: u64,
        old_name: &str,
        new_parent: u64,
        new_name: &str,
    ) -> Result<Vec<u8>> {
        let units: Vec<u16> = new_name.encode_utf16().collect();
        if units.len() > 255 {
            return Err(Error::new("ntfs: destination name is longer than 255 UTF-16 units"));
        }
        let raw = self.read_mft_bytes(number)?;
        let mut attrs = self.collect_attributes(&raw)?;
        let mut found = false;
        let mut out_key = Vec::new();
        for a in attrs.iter_mut() {
            if let Some((p, n, _ns)) = self.file_name_attr_info(a) {
                if p == old_parent && self.names_equal(&n, old_name) {
                    let key = Self::resident_value(a).unwrap().to_vec();
                    let mut nk = key[..66].to_vec();
                    nk[0..8].copy_from_slice(&new_parent.to_le_bytes());
                    nk[64] = units.len() as u8;
                    nk[65] = 1;
                    for u in &units {
                        nk.extend_from_slice(&u.to_le_bytes());
                    }
                    *a = self.resident_attr(ATTR_FILE_NAME, &nk, None);
                    out_key = nk;
                    found = true;
                    break;
                }
            }
        }
        if !found {
            return Err(Error::new(format!(
                "ntfs: $FILE_NAME for link {old_name:?} not found"
            )));
        }
        self.write_attribute_list(number, &raw, &attrs)?;
        Ok(out_key)
    }

    fn build_reparse_attr(&self, target: &str) -> Result<Vec<u8>> {
        if target.is_empty() || target.contains('\0') {
            return Err(Error::new("ntfs: symbolic link target must be a non-empty path"));
        }
        let units: Vec<u16> = target.encode_utf16().collect();
        let sub_bytes = units.len() * 2;
        if sub_bytes > 0xfffc {
            return Err(Error::new("ntfs: symbolic link target is too long"));
        }
        let mut v = vec![0u8; 20 + sub_bytes * 2];
        v[0..4].copy_from_slice(&IO_REPARSE_TAG_SYMLINK.to_le_bytes());
        let data_len = 12 + sub_bytes * 2;
        v[4..6].copy_from_slice(&(data_len as u16).to_le_bytes());
        v[8..10].copy_from_slice(&0u16.to_le_bytes());
        v[10..12].copy_from_slice(&(sub_bytes as u16).to_le_bytes());
        v[12..14].copy_from_slice(&(sub_bytes as u16).to_le_bytes());
        v[14..16].copy_from_slice(&(sub_bytes as u16).to_le_bytes());
        let abs = target.starts_with('/')
            || target.starts_with('\\')
            || (target.len() >= 3
                && target.as_bytes()[0].is_ascii_alphabetic()
                && target.as_bytes()[1] == b':');
        v[16..20].copy_from_slice(&(if abs { 0u32 } else { 1u32 }).to_le_bytes());
        for (i, u) in units.iter().enumerate() {
            let b = u.to_le_bytes();
            v[20 + i * 2..20 + i * 2 + 2].copy_from_slice(&b);
            v[20 + sub_bytes + i * 2..20 + sub_bytes + i * 2 + 2].copy_from_slice(&b);
        }
        Ok(self.resident_attr(ATTR_REPARSE, &v, None))
    }

    fn create_new_record(
        &self,
        prent: &Record,
        name: &str,
        data: &[u8],
        mtime: Option<u32>,
        extra_attrs: Vec<Vec<u8>>,
        file_attrs: u32,
    ) -> Result<()> {
        let number = self.alloc_mft_record()?;
        let seq = self.record_seq(number).wrapping_add(1).max(1);
        let t = match mtime {
            Some(s) => unix_to_filetime(s),
            None => now_filetime(),
        };
        let times = (t, t, t, t);
        let cs = self.cluster_size as u64;
        let mut clusters: Vec<u64> = Vec::new();
        let mut alloc_size = data.len() as u64;
        let mut raw_res: Result<Vec<u8>>;
        if data.len() <= 700 {
            let dattr = self.resident_attr(ATTR_DATA, data, None);
            raw_res = self.build_record_ex(
                number,
                seq,
                prent.number,
                name,
                false,
                Some(dattr),
                extra_attrs.clone(),
                times,
                data.len() as u64,
                file_attrs,
            );
        } else {
            raw_res = Err(Error::new("ntfs: need non-resident data"));
        }
        if raw_res.is_err() {
            let (dattr, cl) = match self.build_data_attr_named("", data, true) {
                Ok(v) => v,
                Err(e) => {
                    let _ = self.free_mft_record(number);
                    return Err(e);
                }
            };
            clusters = cl;
            alloc_size = clusters.len() as u64 * cs;
            raw_res = self.build_record_ex(
                number,
                seq,
                prent.number,
                name,
                false,
                Some(dattr),
                extra_attrs,
                times,
                data.len() as u64,
                file_attrs,
            );
        }
        let raw = match raw_res {
            Ok(r) => r,
            Err(e) => {
                if !clusters.is_empty() {
                    let _ = self.free_clusters(&clusters);
                }
                let _ = self.free_mft_record(number);
                return Err(e);
            }
        };
        if let Err(e) = self.write_record(number, &raw) {
            if !clusters.is_empty() {
                let _ = self.free_clusters(&clusters);
            }
            let _ = self.free_mft_record(number);
            return Err(e);
        }
        let key = index_key_flags(
            prent.number,
            name,
            false,
            alloc_size,
            data.len() as u64,
            times,
            file_attrs,
        );
        let child_ref = number | ((seq as u64) << 48);
        if let Err(e) = self.insert_index_entry(prent, child_ref, &key) {
            if !clusters.is_empty() {
                let _ = self.free_clusters(&clusters);
            }
            let _ = self.clear_mft_record_inuse(number);
            return Err(e);
        }
        Ok(())
    }

    pub fn create_file(&self, path: &str, data: &[u8]) -> Result<()> {
        self.create_file_with(path, data, None)
    }

    pub fn create_file_with(&self, path: &str, data: &[u8], mtime: Option<u32>) -> Result<()> {
        self.check_writable()?;
        let (parent, name) = Self::split(path);
        if name.is_empty() {
            return Err(Error::new("ntfs: bad file name"));
        }
        if name.encode_utf16().count() > 255 {
            return Err(Error::new("ntfs: file name is longer than 255 UTF-16 units"));
        }
        let prent = self.resolve_record(&parent)?;
        if !prent.is_dir {
            return Err(Error::new(format!("ntfs: {parent} is not a directory")));
        }
        if let Some(child) = self.find_child(&prent, &name)? {
            let crec = self.record(child)?;
            if crec.is_dir {
                return Err(Error::new(format!("ntfs: {path} is a directory")));
            }
            return self.write_stream_data(child, "", data, true, true);
        }
        self.create_new_record(&prent, &name, data, mtime, Vec::new(), 0)
    }

    pub fn mkdir(&self, path: &str) -> Result<()> {
        self.mkdir_with(path, None)
    }

    pub fn mkdir_with(&self, path: &str, mtime: Option<u32>) -> Result<()> {
        self.check_writable()?;
        let (parent, name) = Self::split(path);
        if name.is_empty() {
            return Err(Error::new("ntfs: bad directory name"));
        }
        if name.encode_utf16().count() > 255 {
            return Err(Error::new("ntfs: directory name is longer than 255 UTF-16 units"));
        }
        let prent = self.resolve_record(&parent)?;
        if !prent.is_dir {
            return Err(Error::new(format!("ntfs: {parent} is not a directory")));
        }
        if self.find_child(&prent, &name)?.is_some() {
            return Err(Error::new(format!("ntfs: {path} already exists")));
        }
        let number = self.alloc_mft_record()?;
        let seq = self.record_seq(number).wrapping_add(1).max(1);
        let t = match mtime {
            Some(s) => unix_to_filetime(s),
            None => now_filetime(),
        };
        let times = (t, t, t, t);
        let raw = match self.build_record_ex(
            number,
            seq,
            prent.number,
            &name,
            true,
            None,
            Vec::new(),
            times,
            0,
            FILE_ATTR_DIRECTORY,
        ) {
            Ok(r) => r,
            Err(e) => {
                let _ = self.free_mft_record(number);
                return Err(e);
            }
        };
        if let Err(e) = self.write_record(number, &raw) {
            let _ = self.free_mft_record(number);
            return Err(e);
        }
        let child_ref = number | ((seq as u64) << 48);
        let key = index_key_flags(prent.number, &name, true, 0, 0, times, 0);
        if let Err(e) = self.insert_index_entry(&prent, child_ref, &key) {
            let _ = self.clear_mft_record_inuse(number);
            return Err(e);
        }
        Ok(())
    }

    pub fn remove(&self, path: &str) -> Result<()> {
        self.check_writable()?;
        let (parent, name) = Self::split(path);
        if name.is_empty() || path.trim_end_matches('/') == "/" {
            return Err(Error::new("ntfs: cannot remove the root directory"));
        }
        let prent = self.resolve_record(&parent)?;
        if !prent.is_dir {
            return Err(Error::new(format!("ntfs: {parent} is not a directory")));
        }
        self.remove_child_entry(&prent, &name, true)
    }

    pub fn rename(&self, src: &str, dst: &str) -> Result<()> {
        self.check_writable()?;
        let (sparent, sname) = Self::split(src);
        let (dparent, dname) = Self::split(dst);
        if sname.is_empty() || dname.is_empty()
            || src.trim_end_matches('/') == "/" || dst.trim_end_matches('/') == "/"
        {
            return Err(Error::new("ntfs: cannot rename the root directory"));
        }
        if sname == "." || sname == ".." || dname == "." || dname == ".." {
            return Err(Error::new("ntfs: '.' and '..' are reserved names"));
        }
        if dname.encode_utf16().count() > 255 {
            return Err(Error::new("ntfs: destination name is longer than 255 UTF-16 units"));
        }
        let sp = self.resolve_record(&sparent)?;
        let dp = self.resolve_record(&dparent)?;
        if !sp.is_dir || !dp.is_dir {
            return Err(Error::new("ntfs: rename source or destination parent is not a directory"));
        }
        let src_child = self
            .find_child(&sp, &sname)?
            .ok_or_else(|| Error::new(format!("ntfs: {src}: no such file or directory")))?;
        if sp.number == dp.number && sname == dname {
            return Ok(());
        }
        let src_rec = self.record(src_child)?;
        if src_rec.is_dir {
            // reject moving a directory into its own subtree before any write
            let mut cur = dp.number;
            let mut guard = 0;
            while cur != 5 && guard < 128 {
                if cur == src_child {
                    return Err(Error::new("ntfs: cannot move a directory into itself"));
                }
                let r = self.record(cur)?;
                match self.parent_of(&r) {
                    Some(p) if p != cur => cur = p,
                    _ => break,
                }
                guard += 1;
            }
            if cur == src_child {
                return Err(Error::new("ntfs: cannot move a directory into itself"));
            }
        }
        if let Some(dst_child) = self.find_child(&dp, &dname)? {
            if dst_child == src_child {
                if sp.number != dp.number || !self.names_equal(&sname, &dname) {
                    // Both names are distinct hard links to the same inode
                    // (or the same link in another directory): POSIX rename
                    // leaves both links untouched.  A same-directory rename
                    // that only changes case still falls through and updates
                    // the stored spelling.
                    return Ok(());
                }
            } else {
                let drec = self.record(dst_child)?;
                if drec.is_dir != src_rec.is_dir {
                    return Err(Error::new(
                        "ntfs: cannot overwrite a directory with a file or a file with a directory",
                    ));
                }
                if drec.is_dir {
                    let items = self.dir_items(&drec)?;
                    if items.iter().any(|it| it.name != ".") {
                        return Err(Error::new("ntfs: destination directory is not empty"));
                    }
                }
                self.remove_child_entry(&dp, &dname, true)?;
            }
        }
        // Rewrite the matching $FILE_NAME attribute first, so a record-size
        // failure leaves both directory indexes untouched.
        let new_key = self.rewrite_file_name_link(src_child, sp.number, &sname, dp.number, &dname)?;
        let sp = self.record(sp.number)?;
        let dp = self.record(dp.number)?;
        let entries_src = self.dir_entries_without_link(&sp, src_child, &sname)?;
        let seq = rd_le16(&self.read_mft_bytes(src_child)?, 16) as u64;
        let file_ref = src_child | (seq << 48);
        let res = if sp.number == dp.number {
            let mut entries = entries_src;
            entries.push((file_ref, new_key.clone()));
            self.rebuild_dir_index(sp.number, &entries)
        } else {
            match self.rebuild_dir_index(sp.number, &entries_src) {
                Ok(()) => {
                    let mut dentries = self.flatten_dir_entries(&dp)?;
                    dentries.push((file_ref, new_key.clone()));
                    self.rebuild_dir_index(dp.number, &dentries)
                }
                Err(e) => Err(e),
            }
        };
        if let Err(e) = res {
            let _ = self.rewrite_file_name_link(src_child, dp.number, &dname, sp.number, &sname);
            return Err(e);
        }
        Ok(())
    }

    /// Create a hard link `dst` pointing at the same MFT record as `src`.
    pub fn link(&self, src: &str, dst: &str) -> Result<()> {
        self.check_writable()?;
        let (sparent, sname) = Self::split(src);
        let (dparent, dname) = Self::split(dst);
        if sname.is_empty() || dname.is_empty()
            || src.trim_end_matches('/') == "/" || dst.trim_end_matches('/') == "/"
        {
            return Err(Error::new("ntfs: cannot hard-link the root directory"));
        }
        if sname == "." || sname == ".." || dname == "." || dname == ".." {
            return Err(Error::new("ntfs: '.' and '..' are reserved names"));
        }
        if dname.encode_utf16().count() > 255 {
            return Err(Error::new("ntfs: destination name is longer than 255 UTF-16 units"));
        }
        let sp = self.resolve_record(&sparent)?;
        let dp = self.resolve_record(&dparent)?;
        if !sp.is_dir || !dp.is_dir {
            return Err(Error::new("ntfs: link source or destination parent is not a directory"));
        }
        let src_child = self
            .find_child(&sp, &sname)?
            .ok_or_else(|| Error::new(format!("ntfs: {src}: no such file or directory")))?;
        if self.find_child(&dp, &dname)?.is_some() {
            return Err(Error::new(format!("ntfs: {dst}: already exists")));
        }
        let rec = self.record(src_child)?;
        if rec.is_dir {
            return Err(Error::new("ntfs: hard links to directories are not supported"));
        }
        let links = self.record_link_count(src_child, &rec)?;
        let primary = rec
            .attrs
            .iter()
            .find(|a| a.kind == ATTR_FILE_NAME && a.value.len() >= 66 && a.value[65] != 2)
            .ok_or_else(|| Error::new("ntfs: record has no $FILE_NAME"))?;
        let mut new_key = primary.value[..66].to_vec();
        new_key[0..8].copy_from_slice(&dp.number.to_le_bytes());
        let units: Vec<u16> = dname.encode_utf16().collect();
        new_key[64] = units.len() as u8;
        new_key[65] = 1;
        for u in units {
            new_key.extend_from_slice(&u.to_le_bytes());
        }
        let raw = self.read_mft_bytes(src_child)?;
        let attrs0 = self.collect_attributes(&raw)?;
        let mut attrs = attrs0.clone();
        let at = Self::attr_insert_pos(&attrs, ATTR_FILE_NAME);
        attrs.insert(at, self.resident_attr(ATTR_FILE_NAME, &new_key, None));
        let mut head = raw.clone();
        let new_links = (links + 1).min(u16::MAX as u32) as u16;
        head[18..20].copy_from_slice(&new_links.to_le_bytes());
        let out = match self.serialize_record(&head, &attrs) {
            Ok(o) => o,
            Err(e) => return Err(e),
        };
        self.write_record(src_child, &out)?;
        let seq = rd_le16(&raw, 16) as u64;
        let file_ref = src_child | (seq << 48);
        if let Err(e) = self.insert_index_entry(&dp, file_ref, &new_key) {
            let _ = self.write_attribute_list(src_child, &raw, &attrs0);
            return Err(e);
        }
        Ok(())
    }

    /// Truncate or extend the default data stream. Growth past 700 bytes
    /// promotes a resident stream to a sparse non-resident stream; shrinking
    /// frees whole clusters and zeroes the partial tail cluster.
    pub fn truncate(&self, path: &str, size: u64) -> Result<()> {
        self.check_writable()?;
        let rec = self.resolve_record(path)?;
        if rec.is_dir {
            return Err(Error::new(format!("ntfs: {path} is a directory")));
        }
        self.truncate_stream_impl(rec.number, "", size, true)
    }

    pub fn truncate_stream(&self, path: &str, stream: &str, size: u64) -> Result<()> {
        self.check_writable()?;
        if stream.is_empty() {
            return self.truncate(path, size);
        }
        let rec = self.resolve_record(path)?;
        if rec.is_dir {
            return Err(Error::new(format!("ntfs: {path} is a directory")));
        }
        self.truncate_stream_impl(rec.number, stream, size, false)
    }

    /// Write an alternate data stream (or the default stream when empty).
    pub fn write_stream(&self, path: &str, stream: &str, data: &[u8]) -> Result<()> {
        self.check_writable()?;
        if stream.is_empty() {
            return self.create_file_with(path, data, None);
        }
        if stream.contains(':') || stream.contains('/') || stream.contains('\\') {
            return Err(Error::new("ntfs: invalid stream name"));
        }
        if stream.encode_utf16().count() > 255 {
            return Err(Error::new("ntfs: stream name is longer than 255 UTF-16 units"));
        }
        let rec = self.resolve_record(path)?;
        if rec.is_dir {
            return Err(Error::new(format!("ntfs: {path} is a directory")));
        }
        self.write_stream_data(rec.number, stream, data, false, false)
    }

    pub fn delete_stream(&self, path: &str, stream: &str) -> Result<()> {
        self.check_writable()?;
        if stream.is_empty() {
            return Err(Error::new(
                "ntfs: cannot delete the default data stream; truncate it to zero instead",
            ));
        }
        let rec = self.resolve_record(path)?;
        if rec.is_dir {
            return Err(Error::new(format!("ntfs: {path} is a directory")));
        }
        let a = rec
            .attrs
            .iter()
            .find(|a| a.kind == ATTR_DATA && self.names_equal(&a.name, stream))
            .cloned()
            .ok_or_else(|| Error::new(format!("ntfs: {path} has no stream {stream:?}")))?;
        if a.flags & FLAG_ENCRYPTED != 0 {
            return Err(Error::new(
                "ntfs: this stream is EFS-encrypted; deleting needs the user's EFS key",
            ));
        }
        self.remove_attribute_named(rec.number, ATTR_DATA, stream)?;
        if a.non_resident {
            let cl = clusters_from_runs(&a.runs);
            if !cl.is_empty() {
                self.free_clusters(&cl)?;
            }
        }
        Ok(())
    }

    fn ea_entries_from_record(&self, rec: &Record) -> Result<Vec<(String, Vec<u8>)>> {
        let Some(a) = rec
            .attrs
            .iter()
            .find(|a| a.kind == ATTR_EA && a.name.is_empty())
        else {
            return Ok(Vec::new());
        };
        let v = if a.non_resident {
            self.read_stream(a)?
        } else {
            a.value.clone()
        };
        let mut out = Vec::new();
        let mut pos = 0usize;
        while pos + 8 <= v.len() {
            let next = rd_le32(&v, pos) as usize;
            let nl = v[pos + 5] as usize;
            let vl = rd_le16(&v, pos + 6) as usize;
            let name_start = pos + 8;
            let name_end = name_start + nl;
            if nl == 0 || name_end + 1 + vl > v.len() {
                break;
            }
            let name = String::from_utf8_lossy(&v[name_start..name_end]).to_string();
            let value = v[name_end + 1..name_end + 1 + vl].to_vec();
            out.push((name, value));
            if next == 0 || pos + next <= pos || pos + next > v.len() {
                break;
            }
            pos += next;
        }
        Ok(out)
    }

    fn build_ea_attrs(&self, entries: &[(String, Vec<u8>)]) -> Result<(Vec<u8>, Vec<u8>)> {
        let mut sorted = entries.to_vec();
        sorted.sort_by(|a, b| a.0.to_ascii_lowercase().cmp(&b.0.to_ascii_lowercase()));
        let mut v: Vec<u8> = Vec::new();
        let mut packed: usize = 0;
        for (name, val) in &sorted {
            if name.is_empty() {
                return Err(Error::new("ntfs: EA name must not be empty"));
            }
            if !name.is_ascii() || name.bytes().any(|b| b < 0x20 || b == 0x7f) {
                return Err(Error::new(
                    "ntfs: EA names must be printable ASCII (NTFS EAs are byte strings)",
                ));
            }
            let nl = name.len();
            let vl = val.len();
            if nl > 255 {
                return Err(Error::new("ntfs: EA name is longer than 255 bytes"));
            }
            if vl > u16::MAX as usize {
                return Err(Error::new("ntfs: EA value is longer than 65535 bytes"));
            }
            if v.len() + 8 + nl + 1 + vl + 3 > 0xffff {
                return Err(Error::new(
                    "ntfs: combined extended attributes exceed the 64 KiB EA limit",
                ));
            }
            let start = v.len();
            v.resize(start + 8, 0);
            v.extend_from_slice(name.as_bytes());
            v.push(0);
            v.extend_from_slice(val);
            let raw_len = v.len() - start;
            let next = (raw_len + 3) & !3;
            v.resize(start + next, 0);
            v[start..start + 4].copy_from_slice(&(next as u32).to_le_bytes());
            v[start + 4] = 0;
            v[start + 5] = nl as u8;
            v[start + 6..start + 8].copy_from_slice(&(vl as u16).to_le_bytes());
            packed += 5 + nl + vl;
        }
        let mut info = vec![0u8; 8];
        info[0..2].copy_from_slice(&(packed as u16).to_le_bytes());
        info[2..4].copy_from_slice(&0u16.to_le_bytes());
        info[4..8].copy_from_slice(&(v.len() as u32).to_le_bytes());
        Ok((v, info))
    }

    fn store_ea_attrs(&self, number: u64, entries: &[(String, Vec<u8>)]) -> Result<()> {
        let raw = self.read_mft_bytes(number)?;
        let mut attrs = self.collect_attributes(&raw)?;
        // Replacing EA attributes frees any old non-resident EA clusters.
        let mut old_clusters: Vec<u64> = Vec::new();
        for a in attrs.iter().filter(|a| rd_le32(a, 0) == ATTR_EA) {
            if a[8] != 0 {
                let run_off = rd_le16(a, 32) as usize;
                if run_off < a.len() {
                    old_clusters.extend(clusters_from_runs(&parse_runlist(&a[run_off..])));
                }
            }
        }
        if entries.is_empty() {
            attrs.retain(|a| !matches!(rd_le32(a, 0), ATTR_EA | ATTR_EA_INFO));
            self.write_attribute_list(number, &raw, &attrs)?;
        } else {
            let (ea_val, info_val) = self.build_ea_attrs(entries)?;
            let info_attr = self.resident_attr(ATTR_EA_INFO, &info_val, None);
            let mut base = attrs.clone();
            base.retain(|a| !matches!(rd_le32(a, 0), ATTR_EA | ATTR_EA_INFO));
            let add_attrs = |base: &Vec<Vec<u8>>, extra: Vec<Vec<u8>>| {
                let mut out = base.clone();
                for na in extra {
                    let kind = rd_le32(&na, 0);
                    let at = Self::attr_insert_pos(&out, kind);
                    out.insert(at, na);
                }
                out
            };
            let mut new_clusters: Vec<u64> = Vec::new();
            let ea_attr = self.resident_attr(ATTR_EA, &ea_val, None);
            let mut new_attrs = add_attrs(&base, vec![info_attr.clone(), ea_attr]);
            if self.serialize_record(&raw, &new_attrs).is_err() {
                // The packed EA blob can reach 64 KiB; store $EA in clusters
                // when it does not fit in the resident MFT record.
                let (ea_attr, cl) =
                    self.build_nonresident_blob_attr(ATTR_EA, None, &ea_val)?;
                new_clusters = cl;
                new_attrs = add_attrs(&base, vec![info_attr, ea_attr]);
                if let Err(e) = self.serialize_record(&raw, &new_attrs) {
                    if !new_clusters.is_empty() {
                        let _ = self.free_clusters(&new_clusters);
                    }
                    return Err(e);
                }
            }
            let out = self.serialize_record(&raw, &new_attrs)?;
            if let Err(e) = self.write_record(number, &out) {
                if !new_clusters.is_empty() {
                    let _ = self.free_clusters(&new_clusters);
                }
                return Err(e);
            }
        }
        if !old_clusters.is_empty() {
            self.free_clusters(&old_clusters)?;
        }
        Ok(())
    }

    pub fn list_xattr(&self, path: &str) -> Result<Vec<String>> {
        let rec = if path.is_empty() || path == "/" {
            self.root()?
        } else {
            self.resolve_record(path)?
        };
        let mut names: Vec<String> = self
            .ea_entries_from_record(&rec)?
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        names.sort_by(|a, b| a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase()));
        Ok(names)
    }

    pub fn get_xattr(&self, path: &str, name: &str) -> Result<Vec<u8>> {
        let rec = if path.is_empty() || path == "/" {
            self.root()?
        } else {
            self.resolve_record(path)?
        };
        for (n, v) in self.ea_entries_from_record(&rec)? {
            if n.eq_ignore_ascii_case(name) {
                return Ok(v);
            }
        }
        Err(Error::new(format!("ntfs: extended attribute {name:?} not found")))
    }

    pub fn set_xattr(&self, path: &str, name: &str, value: &[u8]) -> Result<()> {
        self.check_writable()?;
        let rec = if path.is_empty() || path == "/" {
            self.root()?
        } else {
            self.resolve_record(path)?
        };
        let mut entries = self.ea_entries_from_record(&rec)?;
        if let Some(it) = entries.iter_mut().find(|(n, _)| n.eq_ignore_ascii_case(name)) {
            it.0 = name.to_string();
            it.1 = value.to_vec();
        } else {
            entries.push((name.to_string(), value.to_vec()));
        }
        self.store_ea_attrs(rec.number, &entries)
    }

    pub fn remove_xattr(&self, path: &str, name: &str) -> Result<()> {
        self.check_writable()?;
        let rec = if path.is_empty() || path == "/" {
            self.root()?
        } else {
            self.resolve_record(path)?
        };
        let mut entries = self.ea_entries_from_record(&rec)?;
        let before = entries.len();
        entries.retain(|(n, _)| !n.eq_ignore_ascii_case(name));
        if entries.len() == before {
            return Err(Error::new(format!(
                "ntfs: extended attribute {name:?} not found"
            )));
        }
        self.store_ea_attrs(rec.number, &entries)
    }

    pub fn set_meta(&self, path: &str, mtime: Option<u32>) -> Result<()> {
        self.check_writable()?;
        let Some(secs) = mtime else {
            return Ok(());
        };
        let rec = if path.is_empty() || path == "/" {
            self.root()?
        } else {
            self.resolve_record(path)?
        };
        let ft = unix_to_filetime(secs);
        self.refresh_record_metadata(rec.number, None, None, Some(ft))
    }

    /// Create a symbolic link as a Windows-style IO_REPARSE_TAG_SYMLINK
    /// reparse point. Relative targets set SYMLINK_FLAG_RELATIVE (1).
    pub fn symlink(&self, path: &str, target: &str) -> Result<()> {
        self.symlink_with(path, target, None)
    }

    pub fn symlink_with(&self, path: &str, target: &str, mtime: Option<u32>) -> Result<()> {
        self.check_writable()?;
        let (parent, name) = Self::split(path);
        if name.is_empty() {
            return Err(Error::new("ntfs: bad file name"));
        }
        if name.encode_utf16().count() > 255 {
            return Err(Error::new("ntfs: file name is longer than 255 UTF-16 units"));
        }
        let prent = self.resolve_record(&parent)?;
        if !prent.is_dir {
            return Err(Error::new(format!("ntfs: {parent} is not a directory")));
        }
        if self.find_child(&prent, &name)?.is_some() {
            return Err(Error::new(format!("ntfs: {path} already exists")));
        }
        let reparse = self.build_reparse_attr(target)?;
        self.create_new_record(
            &prent,
            &name,
            &[],
            mtime,
            vec![reparse],
            FILE_ATTR_REPARSE,
        )
    }
}

/// Decompress one LZNT1 chunk (max 4096 output bytes).
fn lznt1_decompress(src: &[u8], max_out: usize) -> Vec<u8> {
    // Mirrors fs/ntfs3/lznt.c:decompress_chunk(): the 12 length/offset bits are
    // split by a position-dependent index (s_max_off), not fixed at 4/12.
    const S_MAX_OFF: [usize; 9] = [0x10, 0x20, 0x40, 0x80, 0x100, 0x200, 0x400, 0x800, 0x1000];
    let mut out: Vec<u8> = Vec::with_capacity(max_out.min(4096));
    let mut i = 0usize;
    while i < src.len() && out.len() < max_out {
        let flags = src[i];
        i += 1;
        for bit in 0..8 {
            if out.len() >= max_out {
                break;
            }
            if flags & (1 << bit) == 0 {
                if i >= src.len() {
                    return out;
                }
                out.push(src[i]);
                i += 1;
            } else {
                if i + 2 > src.len() {
                    return out;
                }
                let pair = u16::from_le_bytes([src[i], src[i + 1]]);
                i += 2;
                let up = out.len();
                let mut index = 0usize;
                while index < 8 && up > S_MAX_OFF[index] {
                    index += 1;
                }
                let bits = 12 - index;
                let offset = 1 + (pair >> bits) as usize;
                let len = 3 + (pair & (((1u16 << bits) - 1) as u16)) as usize;
                if offset > up {
                    // invalid displacement: stop rather than emit garbage
                    return out;
                }
                for _ in 0..len {
                    if out.len() >= max_out {
                        break;
                    }
                    let b = out[out.len() - offset];
                    out.push(b);
                }
            }
        }
    }
    out
}

/// Incremental writer for one NTFS default `$DATA` stream. Files up to the
/// 700-byte resident threshold stay resident; larger files allocate, write and
/// chain clusters in bounded chunks, then replace the `$DATA` attribute and
/// update metadata/directory index keys on finish.
pub struct NtfsStream {
    number: u64,
    pending: Vec<u8>,
    runs: Vec<(u64, u64)>, // (lcn, cluster count)
    clusters: Vec<u64>,
    size: u64,
    mtime: Option<u32>,
    failed: bool,
}

const NTFS_STREAM_FLUSH: usize = 1 << 20;

impl Ntfs {
    pub fn stream_begin(&self, path: &str, mtime: Option<u32>) -> Result<NtfsStream> {
        self.create_file_with(path, &[], mtime)?;
        let rec = self.resolve_record(path)?;
        Ok(NtfsStream {
            number: rec.number,
            pending: Vec::new(),
            runs: Vec::new(),
            clusters: Vec::new(),
            size: 0,
            mtime,
            failed: false,
        })
    }

    fn ntfs_stream_write_aligned(&self, st: &mut NtfsStream, chunk: &[u8]) -> Result<()> {
        let cs = self.cluster_size as usize;
        if chunk.is_empty() {
            return Ok(());
        }
        if cs == 0 || chunk.len() % cs != 0 {
            return Err(Error::new("ntfs: internal streaming flush is not cluster aligned"));
        }
        let nclusters = (chunk.len() / cs) as u64;
        let new_clusters = self.alloc_clusters(nclusters)?;
        for (i, &c) in new_clusters.iter().enumerate() {
            if let Err(e) = self
                .dev
                .write_at(&chunk[i * cs..(i + 1) * cs], self.lcn_to_offset(c))
            {
                let _ = self.free_clusters(&new_clusters);
                return Err(e);
            }
        }
        let mut i = 0usize;
        while i < new_clusters.len() {
            let start = new_clusters[i];
            let mut j = i + 1;
            while j < new_clusters.len() && new_clusters[j] == new_clusters[j - 1] + 1 {
                j += 1;
            }
            if let Some(last) = st.runs.last_mut() {
                if last.0 + last.1 == start {
                    last.1 += (j - i) as u64;
                } else {
                    st.runs.push((start, (j - i) as u64));
                }
            } else {
                st.runs.push((start, (j - i) as u64));
            }
            i = j;
        }
        st.clusters.extend_from_slice(&new_clusters);
        Ok(())
    }

    pub fn stream_write(&self, st: &mut NtfsStream, data: &[u8]) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        st.size = st
            .size
            .checked_add(data.len() as u64)
            .ok_or_else(|| Error::new("ntfs: file size overflow"))?;
        st.pending.extend_from_slice(data);
        let cs = self.cluster_size as usize;
        if cs > 0 && st.pending.len() >= NTFS_STREAM_FLUSH {
            let n = (st.pending.len() / cs) * cs;
            if n >= NTFS_STREAM_FLUSH {
                let rest = st.pending.split_off(n);
                let chunk = std::mem::replace(&mut st.pending, rest);
                if let Err(e) = self.ntfs_stream_write_aligned(st, &chunk) {
                    st.failed = true;
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    pub fn stream_abort(&self, mut st: NtfsStream) {
        if !st.clusters.is_empty() {
            let clusters = std::mem::take(&mut st.clusters);
            let _ = self.free_clusters(&clusters);
        }
        st.runs.clear();
        st.pending.clear();
    }

    pub fn stream_finish(&self, mut st: NtfsStream) -> Result<()> {
        if st.failed {
            self.stream_abort(st);
            return Err(Error::new(
                "ntfs: streaming write failed earlier and was discarded",
            ));
        }
        let cs = self.cluster_size as usize;
        if st.size > 700 && !st.pending.is_empty() {
            let n = st.pending.len();
            let mut chunk = std::mem::take(&mut st.pending);
            if n % cs != 0 {
                chunk.resize(n + (cs - n % cs), 0);
            }
            if let Err(e) = self.ntfs_stream_write_aligned(&mut st, &chunk) {
                self.stream_abort(st);
                return Err(e);
            }
        }
        let raw = match self.read_mft_bytes(st.number) {
            Ok(r) => r,
            Err(e) => {
                self.stream_abort(st);
                return Err(e);
            }
        };
        let attrs_base = match self.collect_attributes(&raw) {
            Ok(a) => a,
            Err(e) => {
                self.stream_abort(st);
                return Err(e);
            }
        };
        let (out, links) = if st.size <= 700 {
            if st.pending.len() as u64 != st.size {
                self.stream_abort(st);
                return Err(Error::new("ntfs: internal streaming state mismatch"));
            }
            let size = st.size;
            let mut attrs = attrs_base.clone();
            let attr = self.resident_attr(ATTR_DATA, &st.pending, None);
            self.upsert_data_attr(&mut attrs, "", attr);
            let links = match self.patch_metadata_attrs(
                &mut attrs,
                false,
                Some(size),
                Some(size),
                st.mtime.map(unix_to_filetime),
            ) {
                Ok(l) => l,
                Err(e) => {
                    self.stream_abort(st);
                    return Err(e);
                }
            };
            match self.serialize_record(&raw, &attrs) {
                Ok(out) => (out, links),
                Err(_) => {
                    // Additional $FILE_NAME/hard-link/EA/ADS attributes can
                    // leave no room for 700 resident bytes; fall back to a
                    // nonresident $DATA attribute, matching write_stream_data.
                    let (attr, clusters) =
                        match self.build_nonresident_blob_attr(ATTR_DATA, None, &st.pending) {
                            Ok(v) => v,
                            Err(e) => {
                                self.stream_abort(st);
                                return Err(e);
                            }
                        };
                    st.clusters.extend_from_slice(&clusters);
                    let alloc = st.clusters.len() as u64 * self.cluster_size as u64;
                    let mut attrs = attrs_base;
                    self.upsert_data_attr(&mut attrs, "", attr);
                    let links = match self.patch_metadata_attrs(
                        &mut attrs,
                        false,
                        Some(size),
                        Some(alloc),
                        st.mtime.map(unix_to_filetime),
                    ) {
                        Ok(l) => l,
                        Err(e) => {
                            self.stream_abort(st);
                            return Err(e);
                        }
                    };
                    let out = match self.serialize_record(&raw, &attrs) {
                        Ok(o) => o,
                        Err(e) => {
                            self.stream_abort(st);
                            return Err(e);
                        }
                    };
                    (out, links)
                }
            }
        } else {
            let runs = st.runs.clone();
            let alloc = st.clusters.len() as u64 * self.cluster_size as u64;
            let attr = self.build_nonresident_attr(ATTR_DATA, None, &runs, st.size, 0, 0);
            let mut attrs = attrs_base;
            self.upsert_data_attr(&mut attrs, "", attr);
            let links = match self.patch_metadata_attrs(
                &mut attrs,
                false,
                Some(st.size),
                Some(alloc),
                st.mtime.map(unix_to_filetime),
            ) {
                Ok(l) => l,
                Err(e) => {
                    self.stream_abort(st);
                    return Err(e);
                }
            };
            let out = match self.serialize_record(&raw, &attrs) {
                Ok(o) => o,
                Err(e) => {
                    self.stream_abort(st);
                    return Err(e);
                }
            };
            (out, links)
        };
        if let Err(e) = self.write_record(st.number, &out) {
            self.stream_abort(st);
            return Err(e);
        }
        let number = st.number;
        st.clusters.clear();
        st.runs.clear();
        let mut first_err: Option<Error> = None;
        for (p, n, k) in links {
            if p != 0 && p != number {
                if let Err(e) = self.replace_dir_entry_key(p, number, &n, &k) {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        if let Some(e) = first_err {
            return Err(e);
        }
        Ok(())
    }
}

