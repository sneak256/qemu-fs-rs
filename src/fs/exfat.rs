// SPDX-License-Identifier: GPL-2.0-or-later
//! exFAT read-only support.  Handles boot-sector validation, FAT chains,
//! NoFatChain contiguous streams, UTF-16 file names with the volume upcase
//! table, timestamps, allocation directories and range reads.

use super::UnifiedEntry;
use crate::io::*;
use std::sync::Arc;

const MAX_DIR_BYTES: usize = 64 << 20;
const MAX_READ_FILE: u64 = 1 << 30;
const MAX_UPCASE_BYTES: u64 = 1 << 20;

#[derive(Clone)]
struct DirEntry {
    name: String,
    upper: Vec<u16>,
    is_dir: bool,
    first_cluster: u32,
    data_len: u64,
    valid_len: u64,
    nofat: bool,
    mtime: u64,
    slot: usize,
}

pub struct Exfat {
    dev: Arc<dyn BlockDevice>,
    bytes_per_sector: u32,
    cluster_bytes: usize,
    cluster_heap_offset: u64, // bytes
    fat_offset: u64,          // bytes, active FAT
    cluster_count: u32,
    root_cluster: u32,
    volume_flags: u16,
    upcase: Vec<u16>,
    label: String,
}

fn parse_timestamp(date: u16, time: u16, tz: u8, cs: u8) -> u64 {
    let year = 1980 + ((date >> 9) & 0x7f) as i64;
    let month = ((date >> 5) & 0x0f) as i64;
    let day = (date & 0x1f) as i64;
    if year < 1980 || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return 0;
    }
    let hour = ((time >> 11) & 0x1f) as i64;
    let min = ((time >> 5) & 0x3f) as i64;
    let sec = ((time & 0x1f) as i64) * 2;
    if hour > 23 || min > 59 || sec > 60 {
        return 0;
    }
    // Days since 1970-01-01 (proleptic Gregorian), Howard Hinnant's algorithm.
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let mut epoch = days * 86400 + hour * 3600 + min * 60 + sec;
    if tz & 0x80 != 0 {
        let raw = (tz & 0x7f) as i64;
        let offset15 = if raw <= 0x3f { raw } else { -(0x80 - raw) };
        epoch -= offset15 * 15 * 60;
    }
    // Keep the 10 ms field from perturbing second-level mtimestamps.
    let _ = cs;
    if epoch < 0 {
        0
    } else {
        epoch as u64
    }
}

impl Exfat {
    pub fn open(dev: Arc<dyn BlockDevice>) -> Result<Self> {
        if dev.size() < 512 {
            return Err(Error::new("exfat: image too small for a boot sector"));
        }
        let b = read_vec(&*dev, 0, 512)?;
        if &b[3..11] != b"EXFAT   " {
            return Err(Error::new("exfat: bad OEM name"));
        }
        if rd_le16(&b, 510) != 0xaa55 {
            return Err(Error::new("exfat: bad boot signature"));
        }
        let volume_length = rd_le64(&b, 72);
        let fat_offset_sectors = rd_le32(&b, 80) as u64;
        let fat_length_sectors = rd_le32(&b, 84) as u64;
        let heap_offset_sectors = rd_le32(&b, 88) as u64;
        let cluster_count = rd_le32(&b, 92);
        let root_cluster = rd_le32(&b, 96);
        let volume_flags = rd_le16(&b, 106);
        let sector_shift = b[108];
        let cluster_shift = b[109];
        let num_fats = b[110];
        if !(9..=12).contains(&sector_shift) {
            return Err(Error::new(format!(
                "exfat: unsupported sector shift {sector_shift}"
            )));
        }
        if cluster_shift > 25 - sector_shift || cluster_shift == 0 {
            return Err(Error::new(format!(
                "exfat: unsupported cluster shift {cluster_shift}"
            )));
        }
        let bytes_per_sector = 1u32 << sector_shift;
        let cluster_bytes = 1usize
            .checked_shl((sector_shift + cluster_shift) as u32)
            .ok_or_else(|| Error::new("exfat: cluster size overflow"))?;
        if cluster_bytes > 32 << 20 || cluster_bytes < 512 {
            return Err(Error::new("exfat: implausible cluster size"));
        }
        if cluster_count == 0 || root_cluster < 2 {
            return Err(Error::new("exfat: invalid cluster count or root cluster"));
        }
        let max_cluster = cluster_count
            .checked_add(1)
            .ok_or_else(|| Error::new("exfat: cluster count overflow"))?;
        if root_cluster > max_cluster {
            return Err(Error::new("exfat: root cluster out of range"));
        }
        if fat_offset_sectors == 0 || fat_length_sectors == 0 || heap_offset_sectors == 0 {
            return Err(Error::new("exfat: invalid FAT or cluster heap offset"));
        }
        if num_fats == 0 || num_fats > 2 {
            return Err(Error::new(format!("exfat: invalid FAT count {num_fats}")));
        }
        let dev_size = dev.size();
        let heap_offset = heap_offset_sectors
            .checked_mul(bytes_per_sector as u64)
            .ok_or_else(|| Error::new("exfat: cluster heap offset overflow"))?;
        let heap_bytes = (cluster_count as u64)
            .checked_mul(cluster_bytes as u64)
            .ok_or_else(|| Error::new("exfat: cluster heap size overflow"))?;
        if heap_offset
            .checked_add(heap_bytes)
            .map_or(true, |end| end > dev_size)
        {
            return Err(Error::new(
                "exfat: cluster heap extends beyond the image",
            ));
        }
        let fat_bytes_total = fat_length_sectors
            .checked_mul(bytes_per_sector as u64)
            .ok_or_else(|| Error::new("exfat: FAT size overflow"))?;
        if fat_bytes_total < (cluster_count as u64 + 2) * 4 {
            return Err(Error::new("exfat: FAT is too small for the cluster count"));
        }
        let active = if volume_flags & 1 != 0 && num_fats > 1 { 1 } else { 0 };
        let fat_offset = (fat_offset_sectors + active * fat_length_sectors)
            .checked_mul(bytes_per_sector as u64)
            .ok_or_else(|| Error::new("exfat: FAT offset overflow"))?;
        if fat_offset
            .checked_add(fat_bytes_total)
            .map_or(true, |end| end > dev_size)
        {
            return Err(Error::new("exfat: FAT extends beyond the image"));
        }
        if volume_length == 0 {
            return Err(Error::new("exfat: zero volume length"));
        }
        let mut s = Exfat {
            dev,
            bytes_per_sector,
            cluster_bytes,
            cluster_heap_offset: heap_offset,
            fat_offset,
            cluster_count,
            root_cluster,
            volume_flags,
            upcase: (0..=0xffffu32).map(|x| x as u16).collect(),
            label: String::new(),
        };
        // Parse the root directory once to locate the upcase table and label.
        // Without a loaded upcase table this uses identity folding; the table
        // itself is read using the FAT chain (system files are regular FAT
        // chains and must be marked contiguous by the spec, but FAT lookup is
        // the stricter interpretation and works for both).
        let root = s.read_dir_bytes(s.root_cluster, None, false)?;
        let mut upcase_entry: Option<(u32, u64)> = None;
        let mut i = 0usize;
        while i + 1 <= root.len() / 32 {
            let o = i * 32;
            match root[o] {
                0x00 => break,
                0x83 => {
                    let n = root[o + 1].min(11) as usize;
                    let mut units = Vec::new();
                    for k in 0..n {
                        units.push(rd_le16(&root, o + 2 + k * 2));
                    }
                    s.label = String::from_utf16_lossy(&units);
                    i += 1;
                }
                0x82 => {
                    let start = rd_le32(&root, o + 20);
                    let size = rd_le64(&root, o + 24);
                    upcase_entry = Some((start, size));
                    i += 1;
                }
                _ => i += 1,
            }
        }
        if let Some((start, size)) = upcase_entry {
            if size == 0 || size > MAX_UPCASE_BYTES || size % 2 != 0 {
                return Err(Error::new(format!("exfat: invalid upcase table size {size}")));
            }
            let raw = s.read_stream(start, size, size, false, 0, size as usize)?;
            let units = (raw.len() / 2).min(65536);
            for k in 0..units {
                s.upcase[k] = rd_le16(&raw, k * 2);
            }
        }
        Ok(s)
    }

    pub fn kind(&self) -> &'static str {
        "exfat"
    }

    pub fn info(&self) -> Vec<(String, String)> {
        let mut v = vec![
            ("bytes_per_sector".into(), self.bytes_per_sector.to_string()),
            ("cluster_size".into(), self.cluster_bytes.to_string()),
            ("clusters".into(), self.cluster_count.to_string()),
            ("root_cluster".into(), self.root_cluster.to_string()),
            ("volume_flags".into(), format!("0x{:04x}", self.volume_flags)),
            ("fat_offset".into(), self.fat_offset.to_string()),
        ];
        if !self.label.is_empty() {
            v.push(("volume_label".into(), self.label.clone()));
        }
        v
    }

    fn max_cluster(&self) -> u32 {
        self.cluster_count + 1
    }

    fn cluster_offset(&self, cluster: u32) -> Result<u64> {
        if cluster < 2 || cluster > self.max_cluster() {
            return Err(Error::new(format!(
                "exfat: cluster {cluster} out of range (2..{})",
                self.max_cluster()
            )));
        }
        let bytes = self
            .cluster_heap_offset
            .checked_add((cluster as u64 - 2) * self.cluster_bytes as u64)
            .ok_or_else(|| Error::new("exfat: cluster offset overflow"))?;
        Ok(bytes)
    }

    fn fat_entry(&self, cluster: u32) -> Result<u32> {
        let off = self
            .fat_offset
            .checked_add(cluster as u64 * 4)
            .ok_or_else(|| Error::new("exfat: FAT offset overflow"))?;
        let b = read_vec(&*self.dev, off, 4)?;
        Ok(rd_le32(&b, 0) & 0x0fff_ffff)
    }

    fn fat_next(&self, cluster: u32) -> Result<Option<u32>> {
        let v = self.fat_entry(cluster)?;
        if v >= 0x0fff_fff8 {
            return Ok(None);
        }
        if v == 0 || v == 0x0fff_fff7 || v < 2 || v > self.max_cluster() {
            return Err(Error::new(format!(
                "exfat: invalid FAT entry 0x{v:08x} for cluster {cluster}"
            )));
        }
        Ok(Some(v))
    }

    /// Read `len` bytes at `offset` from a file/directory stream.  When
    /// `valid_len < data_len`, bytes beyond valid_len are uninitialized and
    /// read as zeroes.
    fn read_stream(
        &self,
        start: u32,
        data_len: u64,
        valid_len: u64,
        nofat: bool,
        offset: u64,
        len: usize,
    ) -> Result<Vec<u8>> {
        if offset >= data_len || len == 0 {
            return Ok(Vec::new());
        }
        let want = (data_len - offset).min(len as u64) as usize;
        let mut out = vec![0u8; want];
        let real = want.min(valid_len.saturating_sub(offset) as usize);
        if real == 0 {
            return Ok(out);
        }
        if start < 2 || start > self.max_cluster() {
            return Err(Error::new(format!(
                "exfat: stream starts at invalid cluster {start}"
            )));
        }
        let cs = self.cluster_bytes as u64;
        let first_ci = offset / cs;
        let last_byte = offset + real as u64 - 1;
        let last_ci = last_byte / cs;
        if last_ci - first_ci + 1 > self.cluster_count as u64 {
            return Err(Error::new("exfat: stream length exceeds cluster count"));
        }
        let mut cur = if nofat {
            if first_ci > u32::MAX as u64 {
                return Err(Error::new("exfat: cluster index overflow"));
            }
            let c = (start as u64)
                .checked_add(first_ci)
                .ok_or_else(|| Error::new("exfat: cluster index overflow"))?;
            if c > self.max_cluster() as u64 {
                return Err(Error::new("exfat: contiguous stream runs past cluster heap"));
            }
            c as u32
        } else {
            let mut c = start;
            let mut idx = 0u64;
            let mut steps = 0u64;
            while idx < first_ci {
                steps += 1;
                if steps > self.cluster_count as u64 {
                    return Err(Error::new("exfat: cluster chain loop"));
                }
                c = self
                    .fat_next(c)?
                    .ok_or_else(|| Error::new("exfat: cluster chain ends before file size"))?;
                idx += 1;
            }
            c
        };
        let mut ci = first_ci;
        let mut pos = offset;
        let mut written = 0usize;
        while ci <= last_ci {
            let in_cluster = (pos % cs) as usize;
            let take = ((cs as usize) - in_cluster).min(real - written);
            let abs = self.cluster_offset(cur)? + in_cluster as u64;
            let b = read_vec(&*self.dev, abs, take)?;
            out[written..written + take].copy_from_slice(&b);
            written += take;
            pos += take as u64;
            if ci < last_ci {
                if nofat {
                    let c = cur as u64 + 1;
                    if c > self.max_cluster() as u64 {
                        return Err(Error::new("exfat: contiguous stream runs past cluster heap"));
                    }
                    cur = c as u32;
                } else {
                    cur = self
                        .fat_next(cur)?
                        .ok_or_else(|| Error::new("exfat: cluster chain ends before file size"))?;
                }
                ci += 1;
            } else {
                break;
            }
        }
        Ok(out)
    }

    fn read_dir_bytes(&self, start: u32, size: Option<u64>, nofat: bool) -> Result<Vec<u8>> {
        let limit = size.unwrap_or(MAX_DIR_BYTES as u64).min(MAX_DIR_BYTES as u64) as usize;
        if let Some(sz) = size {
            if sz > MAX_DIR_BYTES as u64 {
                return Err(Error::new(format!(
                    "exfat: directory stream too large ({sz} bytes)"
                )));
            }
            let raw = self.read_stream(start, sz, sz, nofat, 0, sz as usize)?;
            return Ok(raw);
        }
        if nofat {
            return Err(Error::new("exfat: root directory cannot be contiguous"));
        }
        let mut out = Vec::new();
        let mut cur = start;
        let mut seen = 0u64;
        loop {
            if out.len() >= limit {
                return Err(Error::new("exfat: directory stream exceeds 64 MiB"));
            }
            let off = self.cluster_offset(cur)?;
            let b = read_vec(&*self.dev, off, self.cluster_bytes)?;
            out.extend_from_slice(&b);
            seen += 1;
            if seen > self.cluster_count as u64 {
                return Err(Error::new("exfat: directory cluster chain loop"));
            }
            match self.fat_next(cur)? {
                Some(n) => cur = n,
                None => break,
            }
            if out.len() >= limit {
                return Err(Error::new("exfat: directory stream exceeds 64 MiB"));
            }
        }
        Ok(out)
    }

    fn upcase_units(&self, s: &str) -> Vec<u16> {
        s.encode_utf16()
            .map(|u| self.upcase[u as usize])
            .collect()
    }

    fn parse_dir(&self, raw: &[u8]) -> Vec<DirEntry> {
        let slots = raw.len() / 32;
        let mut out = Vec::new();
        let mut i = 0usize;
        while i < slots {
            let t = raw[i * 32];
            if t == 0x00 {
                break;
            }
            if t == 0x85 {
                let o = i * 32;
                let nsec = raw[o + 1] as usize;
                if nsec < 2 || i + 1 + nsec > slots {
                    i += 1;
                    continue;
                }
                let attr = rd_le16(raw, o + 4);
                let mut stream_first = 0u32;
                let mut stream_len = 0u64;
                let mut stream_valid = 0u64;
                let mut nofat = false;
                let mut name_len = 0usize;
                let mut have_stream = false;
                let mut units: Vec<u16> = Vec::new();
                let mut ok = true;
                for k in 1..=nsec {
                    let so = (i + k) * 32;
                    match raw[so] {
                        0xC0 => {
                            if have_stream {
                                ok = false;
                                break;
                            }
                            have_stream = true;
                            nofat = raw[so + 1] & 0x02 != 0;
                            name_len = raw[so + 3] as usize;
                            stream_valid = rd_le64(raw, so + 8);
                            stream_first = rd_le32(raw, so + 20);
                            stream_len = rd_le64(raw, so + 24);
                        }
                        0xC1 => {
                            if units.len() >= name_len && name_len != 0 {
                                continue;
                            }
                            let take = (name_len.saturating_sub(units.len())).min(15);
                            for c in 0..take {
                                units.push(rd_le16(raw, so + 2 + c * 2));
                            }
                        }
                        0xE0 | 0xE1 | 0xA2 | 0xC2 => {}
                        _ => {
                            // Unknown secondary entry: ignore it, keep the
                            // documented positions of the stream/name entries.
                        }
                    }
                }
                if !ok || !have_stream || name_len == 0 || name_len > 255 || units.len() < name_len {
                    i += 1 + nsec;
                    continue;
                }
                units.truncate(name_len);
                if units.iter().any(|&u| u == 0) {
                    i += 1 + nsec;
                    continue;
                }
                let name = String::from_utf16_lossy(&units);
                if name.is_empty()
                    || name == "."
                    || name == ".."
                    || name.contains('/')
                    || name.contains('\0')
                {
                    i += 1 + nsec;
                    continue;
                }
                let upper = units
                    .iter()
                    .map(|&u| self.upcase[u as usize])
                    .collect::<Vec<_>>();
                let is_dir = attr & 0x10 != 0;
                if is_dir && stream_len == 0 {
                    // An empty directory can still have data_len 0 and no
                    // cluster; that is fine, children simply never exist.
                }
                if stream_valid > stream_len {
                    i += 1 + nsec;
                    continue;
                }
                let mtime = parse_timestamp(
                    rd_le16(raw, o + 14),
                    rd_le16(raw, o + 12),
                    raw[o + 23],
                    raw[o + 21],
                );
                out.push(DirEntry {
                    name,
                    upper,
                    is_dir,
                    first_cluster: stream_first,
                    data_len: stream_len,
                    valid_len: stream_valid,
                    nofat,
                    mtime,
                    slot: i,
                });
                i += 1 + nsec;
                continue;
            }
            i += 1;
        }
        out
    }

    fn dir_entries(&self, cluster: u32, size: Option<u64>, nofat: bool) -> Result<Vec<DirEntry>> {
        let raw = self.read_dir_bytes(cluster, size, nofat)?;
        Ok(self.parse_dir(&raw))
    }

    fn read_roots(&self) -> Result<Vec<DirEntry>> {
        self.dir_entries(self.root_cluster, None, false)
    }

    fn resolve(&self, path: &str) -> Result<Option<DirEntry>> {
        let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        if parts.is_empty() {
            return Ok(None);
        }
        let mut cur = self.read_roots()?;
        let mut found: Option<DirEntry> = None;
        for (idx, part) in parts.iter().enumerate() {
            let want = self.upcase_units(part);
            let e = cur
                .iter()
                .find(|e| e.upper == want)
                .cloned()
                .ok_or_else(|| Error::new(format!("exfat: no such file or directory: {path}")))?;
            if idx + 1 == parts.len() {
                found = Some(e);
            } else {
                if !e.is_dir {
                    return Err(Error::new(format!(
                        "exfat: not a directory: {}",
                        parts[..=idx].join("/")
                    )));
                }
                cur = self.dir_entries(e.first_cluster, Some(e.data_len), e.nofat)?;
            }
        }
        Ok(found)
    }

    fn norm_path(path: &str) -> String {
        let p = path.trim_matches('/');
        if p.is_empty() {
            "/".to_string()
        } else {
            format!("/{}", p)
        }
    }

    fn entry_from_dir(&self, parent: &str, e: &DirEntry) -> UnifiedEntry {
        let base = if parent == "/" { "" } else { parent.trim_end_matches('/') };
        UnifiedEntry {
            name: e.name.clone(),
            path: format!("{base}/{}", e.name),
            is_dir: e.is_dir,
            is_symlink: false,
            size: if e.is_dir { 0 } else { e.data_len },
            mode: if e.is_dir { 0o040755 } else { 0o100644 },
            inode: e.first_cluster,
            inode64: (e.first_cluster as u64) | ((e.slot as u64) << 32),
            mtime: e.mtime,
            link_target: None,
            nlink: None,
        }
    }

    pub fn list(&self, path: &str) -> Result<Vec<UnifiedEntry>> {
        let p = Self::norm_path(path);
        let parts: Vec<&str> = p.split('/').filter(|s| !s.is_empty()).collect();
        let (entries, base) = if parts.is_empty() {
            (self.read_roots()?, "/".to_string())
        } else {
            let mut cur = self.read_roots()?;
            let mut cur_entry: Option<DirEntry> = None;
            for (idx, part) in parts.iter().enumerate() {
                let want = self.upcase_units(part);
                let e = cur
                    .iter()
                    .find(|e| e.upper == want)
                    .cloned()
                    .ok_or_else(|| Error::new(format!("exfat: no such file or directory: {path}")))?;
                cur_entry = Some(e);
                if idx + 1 < parts.len() {
                    let e = cur_entry.as_ref().unwrap();
                    if !e.is_dir {
                        return Err(Error::new(format!("exfat: not a directory: {path}")));
                    }
                    cur = self.dir_entries(e.first_cluster, Some(e.data_len), e.nofat)?;
                }
            }
            let e = cur_entry.ok_or_else(|| Error::new("exfat: invalid path"))?;
            if !e.is_dir {
                return Err(Error::new(format!("exfat: not a directory: {path}")));
            }
            let entries = self.dir_entries(e.first_cluster, Some(e.data_len), e.nofat)?;
            (entries, p.clone())
        };
        Ok(entries
            .iter()
            .map(|e| self.entry_from_dir(&base, e))
            .collect())
    }

    pub fn stat_entry(&self, path: &str) -> Result<UnifiedEntry> {
        let p = Self::norm_path(path);
        match self.resolve(&p)? {
            None => Ok(UnifiedEntry {
                name: "/".into(),
                path: "/".into(),
                is_dir: true,
                is_symlink: false,
                size: 0,
                mode: 0o040755,
                inode: self.root_cluster,
                inode64: self.root_cluster as u64,
                mtime: 0,
                link_target: None,
                nlink: None,
            }),
            Some(e) => {
                let mut u = self.entry_from_dir(&p, &e);
                u.path = p;
                Ok(u)
            }
        }
    }

    pub fn read_range(&self, path: &str, offset: u64, length: usize) -> Result<Vec<u8>> {
        if length > MAX_READ_FILE as usize {
            return Err(Error::new("exfat: read_range request is too large"));
        }
        let e = self
            .resolve(path)?
            .ok_or_else(|| Error::new(format!("exfat: {path} is a directory")))?;
        if e.is_dir {
            return Err(Error::new(format!("exfat: {path} is a directory")));
        }
        if offset >= e.data_len || length == 0 {
            return Ok(Vec::new());
        }
        if e.data_len == 0 {
            return Ok(Vec::new());
        }
        self.read_stream(
            e.first_cluster,
            e.data_len,
            e.valid_len,
            e.nofat,
            offset,
            length,
        )
    }

    pub fn read_file(&self, path: &str) -> Result<Vec<u8>> {
        let e = self
            .resolve(path)?
            .ok_or_else(|| Error::new(format!("exfat: {path} is a directory")))?;
        if e.is_dir {
            return Err(Error::new(format!("exfat: {path} is a directory")));
        }
        if e.data_len > MAX_READ_FILE {
            return Err(Error::new(
                "exfat: file is larger than 1 GiB; use read_range() instead of read_file()",
            ));
        }
        if e.data_len == 0 {
            return Ok(Vec::new());
        }
        self.read_stream(
            e.first_cluster,
            e.data_len,
            e.valid_len,
            e.nofat,
            0,
            e.data_len as usize,
        )
    }
}
