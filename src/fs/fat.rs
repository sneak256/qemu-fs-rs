// SPDX-License-Identifier: GPL-2.0-or-later
//! Read-only FAT12/16/32 filesystem driver.

use crate::io::*;
use std::sync::Arc;

#[derive(Clone)]
pub struct Entry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub attr: u8,
    pub start_cluster: u32,
}

pub struct Fat {
    dev: Arc<dyn BlockDevice>,
    pub fat_bits: u32,
    pub bytes_per_sector: u32,
    pub sectors_per_cluster: u32,
    pub cluster_size: u32,
    pub reserved: u32,
    pub num_fats: u32,
    pub fat_size: u32,
    pub root_entries: u32,
    pub root_cluster: u32,
    pub total_sectors: u64,
    pub label: String,
    pub oem: String,
    pub serial: u32,
    root_dir_offset: u64,
    root_dir_sectors: u64,
    /// next cluster to try in alloc_cluster(); without it a full-volume write
    /// rescans the FAT from cluster 2 for every single cluster (O(n^2))
    alloc_hint: std::sync::atomic::AtomicU32,
    cluster_base_offset: u64,
}

impl Fat {
    pub fn open(dev: Arc<dyn BlockDevice>) -> Result<Fat> {
        let b = read_vec(&*dev, 0, 512)?;
        if b[510] != 0x55 || b[511] != 0xaa {
            return Err(Error::new("fat: bad boot signature"));
        }
        let bytes_per_sector = rd_le16(&b, 11) as u32;
        let sectors_per_cluster = b[13] as u32;
        let reserved = rd_le16(&b, 14) as u32;
        let num_fats = b[16] as u32;
        let root_entries = rd_le16(&b, 17) as u32;
        let total16 = rd_le16(&b, 19) as u64;
        let fat16 = rd_le16(&b, 22) as u32;
        let total32 = rd_le32(&b, 32) as u64;
        let fat32 = rd_le32(&b, 36) as u32;
        let root_cluster = rd_le32(&b, 44);
        let label = if fat16 == 0 {
            String::from_utf8_lossy(&b[71..82]).trim().to_string()
        } else {
            String::from_utf8_lossy(&b[43..54]).trim().to_string()
        };
        let oem = String::from_utf8_lossy(&b[3..11]).trim().to_string();
        let serial = if fat16 == 0 { rd_le32(&b, 67) } else { rd_le32(&b, 39) };
        if bytes_per_sector != 512 && bytes_per_sector != 1024 && bytes_per_sector != 2048 && bytes_per_sector != 4096 {
            return Err(Error::new("fat: bad bytes_per_sector"));
        }
        if sectors_per_cluster == 0 || !sectors_per_cluster.is_power_of_two() {
            return Err(Error::new("fat: bad sectors_per_cluster"));
        }
        let total_sectors = if total16 != 0 { total16 } else { total32 };
        if total_sectors == 0 {
            return Err(Error::new("fat: zero total sectors"));
        }
        let fat_size = if fat16 != 0 { fat16 } else { fat32 };
        if fat_size == 0 {
            return Err(Error::new("fat: zero FAT size"));
        }
        // FAT spec: data sectors = total - reserved - FATs - root dir; the
        // cluster count drives the FAT12/16/32 decision
        let root_dir_sectors =
            ((root_entries as u32 * 32 + bytes_per_sector as u32 - 1) / bytes_per_sector as u32)
                .min(total_sectors as u32);
        let data_sectors = (total_sectors as u32)
            .saturating_sub(reserved as u32 + num_fats as u32 * fat_size as u32 + root_dir_sectors);
        let cluster_count = data_sectors / sectors_per_cluster as u32;
        let fat_bits = if fat16 == 0 {
            32
        } else if cluster_count < 4085 {
            12
        } else if cluster_count < 65525 {
            16
        } else {
            32
        };
        let root_dir_sectors =
            ((root_entries as u64 * 32) + bytes_per_sector as u64 - 1) / bytes_per_sector as u64;
        let root_dir_offset =
            (reserved as u64 + num_fats as u64 * fat_size as u64) * bytes_per_sector as u64;
        let cluster_base_offset = root_dir_offset + root_dir_sectors * bytes_per_sector as u64;
        Ok(Fat {
            dev,
            fat_bits,
            bytes_per_sector,
            sectors_per_cluster,
            cluster_size: bytes_per_sector * sectors_per_cluster,
            reserved,
            num_fats,
            fat_size,
            root_entries,
            root_cluster,
            total_sectors,
            label,
            oem,
            serial,
            root_dir_offset,
            root_dir_sectors,
            cluster_base_offset,
            alloc_hint: std::sync::atomic::AtomicU32::new(2),
        })
    }

    fn fat_entry(&self, cluster: u32) -> Result<u32> {
        let fat_off = self.reserved as u64 * self.bytes_per_sector as u64;
        let v = match self.fat_bits {
            12 => {
                let off = fat_off + (cluster as u64 * 3) / 2;
                let b = read_vec(&*self.dev, off, 2)?;
                let w = rd_le16(&b, 0) as u32;
                if cluster & 1 == 0 {
                    w & 0xfff
                } else {
                    w >> 4
                }
            }
            16 => {
                let off = fat_off + cluster as u64 * 2;
                let b = read_vec(&*self.dev, off, 2)?;
                rd_le16(&b, 0) as u32
            }
            _ => {
                let off = fat_off + cluster as u64 * 4;
                let b = read_vec(&*self.dev, off, 4)?;
                rd_le32(&b, 0) & 0x0fff_ffff
            }
        };
        Ok(v)
    }

    fn is_eoc(&self, c: u32) -> bool {
        match self.fat_bits {
            12 => c >= 0xff8,
            16 => c >= 0xfff8,
            _ => c >= 0x0fff_fff8,
        }
    }

    fn cluster_offset(&self, cluster: u32) -> u64 {
        self.cluster_base_offset + (cluster as u64 - 2) * self.cluster_size as u64
    }

    fn read_chain(&self, start: u32, max: u64) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        let mut c = start;
        let mut guard = 0;
        while !self.is_eoc(c) && c >= 2 && guard < 1_000_000 {
            let off = self.cluster_offset(c);
            let n = ((max - out.len() as u64) as usize).min(self.cluster_size as usize);
            let b = read_vec(&*self.dev, off, n)?;
            out.extend_from_slice(&b);
            if out.len() as u64 >= max {
                break;
            }
            let next = self.fat_entry(c)?;
            if next == 0 || next == c {
                break;
            }
            c = next;
            guard += 1;
        }
        Ok(out)
    }

    fn list_dir_raw(&self, start_cluster: u32, size_hint: u64) -> Result<Vec<Entry>> {
        let data = if self.fat_bits == 12 || (self.fat_bits == 16 && start_cluster == 0) {
            if start_cluster == 0 {
                let n = self.root_entries as u64 * 32;
                read_vec(&*self.dev, self.root_dir_offset, n as usize)?
            } else {
                // directory entries always report size 0, so follow the chain to
                // EOC instead of trusting the hint (FAT12 subdirectories)
                let _ = size_hint;
                self.read_chain(start_cluster, u64::MAX)?.to_vec()
            }
        } else {
            self.read_chain(start_cluster, u64::MAX)?.to_vec()
        };
        let mut out = Vec::new();
        let mut lfn: Vec<(u8, String)> = Vec::new();
        for i in (0..data.len() / 32).map(|x| x * 32) {
            let e = &data[i..i + 32];
            if e[0] == 0 {
                break;
            }
            if e[0] == 0xe5 {
                lfn.clear();
                continue;
            }
            let attr = e[11];
            if attr == 0x0f {
                let seq = e[0] & 0x1f;
                let mut s = String::new();
                for (o, l) in [(1usize, 10usize), (14, 12), (28, 4)] {
                    for k in 0..l / 2 {
                        let u = u16::from_le_bytes([e[o + k * 2], e[o + k * 2 + 1]]);
                        if u == 0 || u == 0xffff {
                            continue;
                        }
                        s.push(char::from_u32(u as u32).unwrap_or('?'));
                    }
                }
                lfn.push((seq, s));
                continue;
            }
            if attr & 0x08 != 0 {
                lfn.clear();
                continue; // volume label
            }
            let base: String = String::from_utf8_lossy(&e[0..8]).trim_end().to_string();
            let ext: String = String::from_utf8_lossy(&e[8..11]).trim_end().to_string();
            let short = if ext.is_empty() {
                base.clone()
            } else {
                format!("{base}.{ext}")
            };
            let name = if !lfn.is_empty() {
                lfn.sort_by_key(|(s, _)| *s);
                lfn.iter().map(|(_, s)| s.clone()).collect::<String>()
            } else if e[0] == 0x05 {
                format!("\u{e5}{}", &short[1..])
            } else {
                short.clone()
            };
            lfn.clear();
            if name == "." || name == ".." {
                continue;
            }
            let cluster = ((rd_le16(e, 20) as u32) << 16) | rd_le16(e, 26) as u32;
            let size = rd_le32(e, 28) as u64;
            out.push(Entry {
                name,
                path: String::new(),
                is_dir: attr & 0x10 != 0,
                size,
                attr,
                start_cluster: cluster,
            });
        }
        Ok(out)
    }

    fn resolve(&self, path: &str) -> Result<(u32, u64, bool)> {
        let mut cluster = if self.fat_bits == 32 { self.root_cluster } else { 0 };
        let mut size = 0u64;
        let mut is_dir = true;
        let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        for (idx, part) in parts.iter().enumerate() {
            if !is_dir {
                return Err(Error::new(format!("fat: {} is not a directory", part)));
            }
            let entries = self.list_dir_raw(cluster, size)?;
            let found = entries
                .iter()
                .find(|e| e.name.eq_ignore_ascii_case(part))
                .cloned()
                .ok_or_else(|| Error::new(format!(
                    "fat: {path}: not found (missing component {part:?})"
                )))?;
            cluster = found.start_cluster;
            size = found.size;
            is_dir = found.is_dir;
            if idx + 1 == parts.len() {
                return Ok((cluster, size, is_dir));
            }
        }
        Ok((cluster, size, is_dir))
    }

    pub fn list(&self, path: &str) -> Result<Vec<Entry>> {
        let (cluster, size, is_dir) = self.resolve(path)?;
        if !is_dir {
            return Err(Error::new(format!("fat: {path} is not a directory")));
        }
        let mut v = self.list_dir_raw(cluster, size)?;
        let base = if path == "/" { String::new() } else { path.trim_end_matches('/').to_string() };
        for e in v.iter_mut() {
            e.path = format!("{base}/{}", e.name);
        }
        Ok(v)
    }

    /// Range read: walks the cluster chain but only fetches the clusters that
    /// overlap the requested range.
    pub fn read_range(&self, path: &str, offset: u64, len: usize) -> Result<Vec<u8>> {
        let (start, size, is_dir) = self.resolve(path)?;
        if is_dir {
            return Err(Error::new(format!("fat: {path} is a directory")));
        }
        if len == 0 || offset >= size {
            return Ok(Vec::new());
        }
        let n = ((size - offset) as usize).min(len);
        let cs = self.cluster_size as u64;
        let mut c = start;
        let mut guard = 0u32;
        let mut skip = offset / cs;
        while skip > 0 {
            if self.is_eoc(c) || c < 2 || guard > 1_000_000 {
                return Ok(Vec::new());
            }
            c = self.fat_entry(c)?;
            skip -= 1;
            guard += 1;
        }
        let mut within = (offset % cs) as usize;
        let mut out = Vec::with_capacity(n);
        while out.len() < n && !self.is_eoc(c) && c >= 2 && guard < 1_000_000 {
            let off = self.cluster_offset(c) + within as u64;
            let take = (self.cluster_size as usize - within).min(n - out.len());
            out.extend_from_slice(&read_vec(&*self.dev, off, take)?);
            within = 0;
            guard += 1;
            if out.len() >= n {
                break;
            }
            c = self.fat_entry(c)?;
        }
        out.truncate(n);
        Ok(out)
    }

    pub fn read_file(&self, path: &str) -> Result<Vec<u8>> {
        let (cluster, size, is_dir) = self.resolve(path)?;
        if is_dir {
            return Err(Error::new(format!("fat: {path} is a directory")));
        }
        let data = self.read_chain(cluster, size.max(1))?;
        let mut d = data;
        d.truncate(size as usize);
        Ok(d)
    }

    pub fn stat(&self, path: &str) -> Result<Entry> {
        let (cluster, size, is_dir) = self.resolve(path)?;
        let name = path.rsplit('/').next().unwrap_or(path).to_string();
        Ok(Entry {
            name,
            path: path.to_string(),
            is_dir,
            size,
            attr: if is_dir { 0x10 } else { 0x20 },
            start_cluster: cluster,
        })
    }

    pub fn info(&self) -> Vec<(String, String)> {
        vec![
            ("type".into(), format!("FAT{}", self.fat_bits)),
            ("oem".into(), self.oem.clone()),
            ("label".into(), self.label.clone()),
            ("serial".into(), format!("{:08x}", self.serial)),
            ("bytes_per_sector".into(), self.bytes_per_sector.to_string()),
            ("sectors_per_cluster".into(), self.sectors_per_cluster.to_string()),
            ("cluster_size".into(), self.cluster_size.to_string()),
            ("reserved_sectors".into(), self.reserved.to_string()),
            ("num_fats".into(), self.num_fats.to_string()),
            ("fat_size_sectors".into(), self.fat_size.to_string()),
            ("root_entries".into(), self.root_entries.to_string()),
            ("total_sectors".into(), self.total_sectors.to_string()),
            (
                "volume_bytes".into(),
                (self.total_sectors * self.bytes_per_sector as u64).to_string(),
            ),
            ("root_dir_sectors".into(), self.root_dir_sectors.to_string()),
        ]
    }
}

// ---------------------------------------------------------------------------
// write support
// ---------------------------------------------------------------------------

fn dos_datetime(t: std::time::SystemTime) -> (u16, u16) {
    let secs = t
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    // civil-from-days, avoids any dependency
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (h, mi, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    let date = (((year - 1980).clamp(0, 127) as u16) << 9)
        | ((m as u16) << 5)
        | d as u16;
    let time = ((h as u16) << 11) | ((mi as u16) << 5) | ((s / 2) as u16);
    (time, date)
}

fn lfn_checksum(short: &[u8; 11]) -> u8 {
    let mut sum: u8 = 0;
    for b in short {
        sum = sum.rotate_right(1).wrapping_add(*b);
    }
    sum
}

const SHORT_OK: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789$%'-_@~`!(){}^#&";

fn short_is_clean(name: &str) -> bool {
    if name.len() > 12 {
        return false;
    }
    let mut dots = 0;
    for c in name.chars() {
        if c == '.' {
            dots += 1;
            continue;
        }
        if !c.is_ascii() {
            return false;
        }
        let u = c as u8;
        if u.is_ascii_lowercase() || !SHORT_OK.contains(&u) {
            return false;
        }
    }
    dots <= 1
}

fn split_83(name: &str) -> (String, String) {
    match name.rfind('.') {
        Some(i) if i > 0 => (name[..i].to_string(), name[i + 1..].to_string()),
        _ => (name.to_string(), String::new()),
    }
}

impl Fat {
    fn max_cluster(&self) -> u32 {
        let data_sectors = self
            .total_sectors
            .saturating_sub(self.reserved as u64 + self.num_fats as u64 * self.fat_size as u64);
        let by_fat = (data_sectors / self.sectors_per_cluster as u64) as u32 + 1;
        // A header may claim more clusters than the image can hold (truncated
        // or malformed images).  Never hand out a cluster whose data would run
        // past the end of the device: that is how a failed write used to leave
        // the volume pointing past its own last sector.
        if self.cluster_size == 0 {
            return by_fat;
        }
        let avail = self.dev.size().saturating_sub(self.cluster_base_offset);
        let by_size = (avail / self.cluster_size as u64) as u32 + 1;
        by_fat.min(by_size.max(1))
    }

    fn set_fat_entry(&self, cluster: u32, value: u32) -> Result<()> {
        let fat_base = self.reserved as u64 * self.bytes_per_sector as u64;
        for copy in 0..self.num_fats as u64 {
            let base = fat_base + copy * self.fat_size as u64 * self.bytes_per_sector as u64;
            match self.fat_bits {
                12 => {
                    let off = base + (cluster as u64 * 3) / 2;
                    let mut b = read_vec(&*self.dev, off, 2)?;
                    let w = rd_le16(&b, 0);
                    let nv = if cluster & 1 == 0 {
                        (w & 0xf000) | (value as u16 & 0x0fff)
                    } else {
                        (w & 0x000f) | ((value as u16 & 0x0fff) << 4)
                    };
                    b[0..2].copy_from_slice(&nv.to_le_bytes());
                    self.dev.write_at(&b, off)?;
                }
                16 => {
                    let off = base + cluster as u64 * 2;
                    self.dev.write_at(&(value as u16).to_le_bytes(), off)?;
                }
                _ => {
                    let off = base + cluster as u64 * 4;
                    let v = value & 0x0fff_ffff;
                    self.dev.write_at(&v.to_le_bytes(), off)?;
                }
            }
        }
        Ok(())
    }

    fn eoc_value(&self) -> u32 {
        match self.fat_bits {
            12 => 0x0fff,
            16 => 0xffff,
            _ => 0x0fff_ffff,
        }
    }

    fn alloc_cluster(&self) -> Result<u32> {
        use std::sync::atomic::Ordering;
        let max = self.max_cluster();
        let start = self.alloc_hint.load(Ordering::Relaxed).max(2);
        let mut c = start;
        let mut wrapped = false;
        loop {
            if c > max {
                if wrapped {
                    break;
                }
                wrapped = true;
                c = 2;
                continue;
            }
            if self.fat_entry(c)? == 0 {
                self.set_fat_entry(c, self.eoc_value())?;
                // zero it so directory listings start on a clean end marker
                self.dev
                    .write_at(&vec![0u8; self.cluster_size as usize], self.cluster_offset(c))?;
                self.bump_fsinfo(-1)?;
                self.alloc_hint.store(c + 1, Ordering::Relaxed);
                return Ok(c);
            }
            c += 1;
        }
        Err(Error::new("fat: no space left on device"))
    }

    fn alloc_chain(&self, count: u64) -> Result<u32> {
        if count == 0 {
            return Ok(0);
        }
        let first = self.alloc_cluster()?;
        let mut prev = first;
        for _ in 1..count {
            match self.alloc_cluster() {
                Ok(c) => {
                    if let Err(e) = self.set_fat_entry(prev, c) {
                        let _ = self.free_chain(first);
                        return Err(e);
                    }
                    prev = c;
                }
                // Out of clusters: release what was taken.  Leaking the partial
                // chain marks the rest of the volume used and every later write
                // fails, which is worse than the ENOSPC itself.
                Err(e) => {
                    let _ = self.free_chain(first);
                    return Err(e);
                }
            }
        }
        Ok(first)
    }

    fn free_chain(&self, start: u32) -> Result<()> {
        let mut c = start;
        let mut guard = 0;
        while c >= 2 && !self.is_eoc(c) && guard < 1_000_000 {
            let next = self.fat_entry(c)?;
            self.set_fat_entry(c, 0)?;
            self.bump_fsinfo(1)?;
            if next < 2 || next == c {
                break;
            }
            c = next;
            guard += 1;
        }
        Ok(())
    }

    fn bump_fsinfo(&self, delta: i32) -> Result<()> {
        if self.fat_bits != 32 {
            return Ok(());
        }
        let off = 512u64;
        let mut b = read_vec(&*self.dev, off, 512)?;
        if rd_le32(&b, 0) != 0x4161_5252 {
            return Ok(());
        }
        let free = rd_le32(&b, 488);
        if free != 0xffff_ffff && free != 0 {
            let nv = (free as i64 + delta as i64).max(0) as u32;
            b[488..492].copy_from_slice(&nv.to_le_bytes());
            self.dev.write_at(&b, off)?;
        }
        Ok(())
    }

    fn dir_bytes(&self, start_cluster: u32, size_hint: u64) -> Result<(Vec<u8>, bool)> {
        let is_root = start_cluster == 0 || (self.fat_bits != 32 && start_cluster == 0);
        if is_root && self.fat_bits != 32 {
            let n = self.root_entries as u64 * 32;
            return Ok((read_vec(&*self.dev, self.root_dir_offset, n as usize)?, true));
        }
        let sc = if start_cluster == 0 { self.root_cluster } else { start_cluster };
        let mut data = self.read_chain(sc, u64::MAX)?;
        if data.is_empty() {
            data = vec![0u8; self.cluster_size as usize];
        }
        let _ = size_hint;
        Ok((data, false))
    }

    fn flush_dir(&self, start_cluster: u32, data: &[u8]) -> Result<()> {
        if self.fat_bits != 32 && start_cluster == 0 {
            if data.len() as u64 > self.root_entries as u64 * 32 {
                return Err(Error::new("fat: root directory is full"));
            }
            self.dev.write_at(data, self.root_dir_offset)?;
            return Ok(());
        }
        let sc = if start_cluster == 0 { self.root_cluster } else { start_cluster };
        let mut c = sc;
        let mut done = 0usize;
        while done < data.len() {
            let n = (data.len() - done).min(self.cluster_size as usize);
            self.dev.write_at(&data[done..done + n], self.cluster_offset(c))?;
            done += n;
            if done >= data.len() {
                break;
            }
            let next = self.fat_entry(c)?;
            if next < 2 || self.is_eoc(next) {
                break;
            }
            c = next;
        }
        Ok(())
    }

    fn dir_slots(data: &[u8]) -> Vec<(usize, [u8; 32], Vec<usize>)> {
        let mut out: Vec<(usize, [u8; 32], Vec<usize>)> = Vec::new();
        let mut lfn: Vec<usize> = Vec::new();
        for i in (0..data.len().saturating_sub(31)).step_by(32) {
            let mut e = [0u8; 32];
            e.copy_from_slice(&data[i..i + 32]);
            if e[0] == 0 {
                break;
            }
            if e[0] == 0xe5 {
                lfn.clear();
                continue;
            }
            if e[11] == 0x0f {
                lfn.push(i);
                continue;
            }
            if e[11] & 0x08 != 0 {
                lfn.clear();
                continue;
            }
            out.push((i, e, std::mem::take(&mut lfn)));
        }
        out
    }

    fn slot_name(e: &[u8; 32]) -> String {
        let base = String::from_utf8_lossy(&e[0..8]).trim_end().to_string();
        let ext = String::from_utf8_lossy(&e[8..11]).trim_end().to_string();
        if ext.is_empty() {
            base
        } else {
            format!("{base}.{ext}")
        }
    }

    fn insert_entry(
        &self,
        dir_cluster: u32,
        name: &str,
        attr: u8,
        cluster: u32,
        size: u32,
    ) -> Result<()> {
        let (mut data, _is_root) = self.dir_bytes(dir_cluster, 0)?;
        let (time, date) = dos_datetime(std::time::SystemTime::now());

        // short name + optional long name entries
        let (base, ext) = split_83(name);
        let need_lfn = !short_is_clean(name);
        let existing: Vec<String> = Self::dir_slots(&data)
            .iter()
            .map(|(_, e, _)| Self::slot_name(e).to_uppercase())
            .collect();
        let (mut short, mut lfn_needed) = if need_lfn {
            (String::new(), true)
        } else {
            (name.to_uppercase(), false)
        };
        if !lfn_needed {
            // still need a numeric tail when the plain 8.3 form is taken
            let (b, e) = split_83(&short);
            let cand = if e.is_empty() { b.clone() } else { format!("{b}.{e}") };
            if existing.contains(&cand) {
                lfn_needed = true;
            } else {
                short = cand;
            }
        }
        if lfn_needed {
            let mut tail = 1;
            loop {
                let suffix = format!("~{tail}");
                let eb = base.chars().filter(|c| c.is_ascii()).take(8 - suffix.len()).collect::<String>();
                let eb = eb
                    .chars()
                    .map(|c| {
                        let u = c.to_ascii_uppercase() as u8;
                        if SHORT_OK.contains(&u) { u as char } else { '_' }
                    })
                    .collect::<String>();
                let ee: String = ext
                    .chars()
                    .filter(|c| c.is_ascii())
                    .take(3)
                    .map(|c| {
                        let u = c.to_ascii_uppercase() as u8;
                        if SHORT_OK.contains(&u) { u as char } else { '_' }
                    })
                    .collect();
                let cand = if ee.is_empty() {
                    format!("{eb}{suffix}")
                } else {
                    format!("{eb}{suffix}.{ee}")
                };
                if !existing.contains(&cand.to_uppercase()) {
                    short = cand;
                    break;
                }
                tail += 1;
                if tail > 9999 {
                    return Err(Error::new("fat: cannot build a unique short name"));
                }
            }
        }
        let mut short11 = [b' '; 11];
        let (sb, se) = split_83(&short);
        for (i, c) in sb.bytes().take(8).enumerate() {
            short11[i] = c;
        }
        for (i, c) in se.bytes().take(3).enumerate() {
            short11[8 + i] = c;
        }

        let mut lfn_bytes: Vec<[u8; 32]> = Vec::new();
        if lfn_needed {
            let u: Vec<u16> = name.encode_utf16().collect();
            let chunks = (u.len() + 12) / 13;
            let chk = lfn_checksum(&short11);
            for seq in (0..chunks).rev() {
                let mut e = [0xffu8; 32];
                let mut idx = seq * 13;
                let mut slot = 0usize;
                for o in [1usize, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30] {
                    // unused characters: one NUL terminator, then 0xFFFF padding
                    let v = if idx < u.len() {
                        u[idx]
                    } else if idx == u.len() {
                        0x0000
                    } else {
                        0xffff
                    };
                    e[o..o + 2].copy_from_slice(&v.to_le_bytes());
                    idx += 1;
                    slot += 1;
                }
                let _ = slot;
                e[0] = (seq as u8 + 1) | if seq + 1 == chunks { 0x40 } else { 0 };
                e[11] = 0x0f;
                e[12] = 0;
                e[13] = chk;
                e[26] = 0;
                e[27] = 0;
                lfn_bytes.push(e);
            }
        }
        let mut ent = [0u8; 32];
        ent[0..11].copy_from_slice(&short11);
        ent[11] = attr;
        ent[13] = 0;
        ent[14..16].copy_from_slice(&time.to_le_bytes());
        ent[16..18].copy_from_slice(&date.to_le_bytes());
        ent[18..20].copy_from_slice(&date.to_le_bytes());
        ent[20..22].copy_from_slice(&((cluster >> 16) as u16).to_le_bytes());
        ent[22..24].copy_from_slice(&time.to_le_bytes());
        ent[24..26].copy_from_slice(&date.to_le_bytes());
        ent[26..28].copy_from_slice(&(cluster as u16).to_le_bytes());
        ent[28..32].copy_from_slice(&size.to_le_bytes());

        let need = lfn_bytes.len() + 1;
        // find a run of `need` free slots
        let mut run_start: Option<usize> = None;
        let mut run = 0usize;
        let mut end_of_dir = data.len();
        for i in (0..data.len().saturating_sub(31)).step_by(32) {
            let free = data[i] == 0x00 || data[i] == 0xe5;
            if data[i] == 0x00 {
                end_of_dir = end_of_dir.min(i);
            }
            if free {
                if run == 0 {
                    run_start = Some(i);
                }
                run += 1;
                if run == need {
                    break;
                }
            } else {
                run = 0;
                run_start = None;
            }
        }
        let slot = if run >= need {
            run_start.unwrap()
        } else {
            // grow the directory: a long name can need more than one cluster,
            // so keep appending clusters until the whole LFN run fits
            if self.fat_bits != 32 && dir_cluster == 0 {
                return Err(Error::new("fat: root directory is full"));
            }
            let sc = if dir_cluster == 0 { self.root_cluster } else { dir_cluster };
            // entries must start at the first 0x00 terminator: readers stop
            // there, so appending at the end of the chain would be invisible
            let start = end_of_dir.min(data.len());
            while data.len() < start + need * 32 {
                let extra = self.alloc_cluster()?;
                let mut c = sc;
                loop {
                    let next = self.fat_entry(c)?;
                    if next < 2 || self.is_eoc(next) {
                        self.set_fat_entry(c, extra)?;
                        break;
                    }
                    c = next;
                }
                data.resize(data.len() + self.cluster_size as usize, 0);
                if data.len() > 32 * 1024 * 1024 {
                    return Err(Error::new("fat: directory grew past 32 MiB, refusing"));
                }
            }
            start
        };
        for (k, e) in lfn_bytes.iter().enumerate() {
            data[slot + k * 32..slot + k * 32 + 32].copy_from_slice(e);
        }
        let ent_off = slot + lfn_bytes.len() * 32;
        data[ent_off..ent_off + 32].copy_from_slice(&ent);
        let _ = end_of_dir;
        self.flush_dir(dir_cluster, &data)
    }

    fn update_entry(
        &self,
        dir_cluster: u32,
        name: &str,
        cluster: u32,
        size: u32,
    ) -> Result<()> {
        let (mut data, _) = self.dir_bytes(dir_cluster, 0)?;
        let (time, date) = dos_datetime(std::time::SystemTime::now());
        let entries = self.list_dir_raw(dir_cluster, 0)?;
        let want = entries
            .iter()
            .find(|e| e.name.eq_ignore_ascii_case(name))
            .map(|e| e.name.clone());
        let Some(want) = want else {
            return Err(Error::new(format!("fat: {name}: not found")));
        };
        let mut fragments: Vec<(u8, String)> = Vec::new();
        let mut target: Option<usize> = None;
        for i in (0..data.len().saturating_sub(31)).step_by(32) {
            let e = &data[i..i + 32];
            if e[0] == 0 {
                break;
            }
            if e[0] == 0xe5 {
                fragments.clear();
                continue;
            }
            if e[11] == 0x0f {
                // LFN entries also set bit 0x08, so handle them before the
                // volume-label/deleted check below
                let mut s = String::new();
                for (o, l) in [(1usize, 10usize), (14, 12), (28, 4)] {
                    for k in 0..l / 2 {
                        let u = u16::from_le_bytes([e[o + k * 2], e[o + k * 2 + 1]]);
                        if u == 0 || u == 0xffff {
                            continue;
                        }
                        s.push(char::from_u32(u as u32).unwrap_or('?'));
                    }
                }
                // sequence number 1 is the *last* fragment on disk, so the
                // raw order is reversed; sort before assembling
                fragments.push((e[0] & 0x1f, s));
                continue;
            }
            if e[11] & 0x08 != 0 {
                fragments.clear();
                continue;
            }
            let short = Self::slot_name(&[{
                let mut a = [0u8; 32];
                a.copy_from_slice(e);
                a
            }][0]);
            let nm = if fragments.is_empty() {
                short
            } else {
                // sequence 1 holds the first 13 chars and sits last on disk
                fragments.sort_by_key(|f| f.0);
                let mut joined = String::new();
                for (_, piece) in &fragments {
                    joined.push_str(piece);
                }
                joined
            };
            if nm.eq_ignore_ascii_case(&want) {
                target = Some(i);
                break;
            }
            fragments.clear();
        }
        let Some(off) = target else {
            return Err(Error::new(format!("fat: {name}: entry not found")));
        };
        data[off + 22..off + 24].copy_from_slice(&time.to_le_bytes());
        data[off + 24..off + 26].copy_from_slice(&date.to_le_bytes());
        data[off + 20..off + 22].copy_from_slice(&((cluster >> 16) as u16).to_le_bytes());
        data[off + 26..off + 28].copy_from_slice(&(cluster as u16).to_le_bytes());
        data[off + 28..off + 32].copy_from_slice(&size.to_le_bytes());
        self.flush_dir(dir_cluster, &data)
    }

    fn split_parent(path: &str) -> (String, String) {
        let p = path.trim_end_matches('/');
        let idx = p.rfind('/');
        match idx {
            Some(0) | None => ("/".to_string(), p.trim_start_matches('/').to_string()),
            Some(i) => (p[..i].to_string(), p[i + 1..].to_string()),
        }
    }

    pub fn writable(&self) -> bool {
        self.dev.writable()
    }

    /// Create (or overwrite) a file with the given contents.
    pub fn create_file(&self, path: &str, data: &[u8]) -> Result<()> {
        let (parent, name) = Self::split_parent(path);
        if name.is_empty() {
            return Err(Error::new("fat: bad file name"));
        }
        let (pcluster, _psize, pdir) = self.resolve(&parent)?;
        if !pdir {
            return Err(Error::new(format!("fat: {parent} is not a directory")));
        }
        let pdir = if self.fat_bits == 32 && parent == "/" { self.root_cluster } else { pcluster };
        let existing = self.list_dir_raw(pdir, 0)?;
        if let Some(e) = existing.iter().find(|e| e.name.eq_ignore_ascii_case(&name)) {
            if e.is_dir {
                return Err(Error::new(format!("fat: {path} is a directory")));
            }
            let old_first = e.start_cluster;
            let clusters = (data.len() as u64 + self.cluster_size as u64 - 1) / self.cluster_size as u64;
            // allocate and write first, update the entry, and only then release
            // the old chain: a full volume must not destroy the existing file
            let first = self.alloc_chain(clusters)?;
            let staged = self
                .write_chain(first, data)
                .and_then(|_| self.update_entry(pdir, &name, first, data.len() as u32));
            if let Err(e) = staged {
                let _ = self.free_chain(first);
                return Err(e);
            }
            self.free_chain(old_first)?;
            return Ok(());
        }
        let clusters = (data.len() as u64 + self.cluster_size as u64 - 1) / self.cluster_size as u64;
        let first = self.alloc_chain(clusters)?;
        let staged = self
            .write_chain(first, data)
            .and_then(|_| self.insert_entry(pdir, &name, 0x20, first, data.len() as u32));
        if let Err(e) = staged {
            let _ = self.free_chain(first);
            return Err(e);
        }
        Ok(())
    }

    fn write_chain(&self, start: u32, data: &[u8]) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let mut c = start;
        let mut done = 0usize;
        while done < data.len() {
            let n = (data.len() - done).min(self.cluster_size as usize);
            let mut buf = vec![0u8; self.cluster_size as usize];
            buf[..n].copy_from_slice(&data[done..done + n]);
            self.dev.write_at(&buf, self.cluster_offset(c))?;
            done += n;
            if done >= data.len() {
                break;
            }
            let next = self.fat_entry(c)?;
            if next < 2 || self.is_eoc(next) {
                return Err(Error::new("fat: short chain while writing"));
            }
            c = next;
        }
        Ok(())
    }

    pub fn mkdir(&self, path: &str) -> Result<()> {
        let (parent, name) = Self::split_parent(path);
        if name.is_empty() {
            return Err(Error::new("fat: bad directory name"));
        }
        let (pcluster, _psize, pdir) = self.resolve(&parent)?;
        if !pdir {
            return Err(Error::new(format!("fat: {parent} is not a directory")));
        }
        let pdir = if self.fat_bits == 32 && parent == "/" { self.root_cluster } else { pcluster };
        if self
            .list_dir_raw(pdir, 0)?
            .iter()
            .any(|e| e.name.eq_ignore_ascii_case(&name))
        {
            return Err(Error::new(format!("fat: {path} already exists")));
        }
        let cluster = self.alloc_cluster()?;
        // "." and ".."
        let (time, date) = dos_datetime(std::time::SystemTime::now());
        let mut buf = vec![0u8; self.cluster_size as usize];
        let dotdot = if pdir == self.root_cluster && self.fat_bits == 32 { 0 } else { pdir };
        for (dots, target) in [(1usize, cluster), (2usize, dotdot)] {
            let off = if dots == 1 { 0 } else { 32 };
            let mut e = [0u8; 32];
            let mut nm = [b' '; 11];
            nm[0] = b'.';
            if dots == 2 {
                nm[1] = b'.';
            }
            e[0..11].copy_from_slice(&nm);
            e[11] = 0x10;
            e[14..16].copy_from_slice(&time.to_le_bytes());
            e[16..18].copy_from_slice(&date.to_le_bytes());
            e[18..20].copy_from_slice(&date.to_le_bytes());
            e[20..22].copy_from_slice(&((target >> 16) as u16).to_le_bytes());
            e[22..24].copy_from_slice(&time.to_le_bytes());
            e[24..26].copy_from_slice(&date.to_le_bytes());
            e[26..28].copy_from_slice(&(target as u16).to_le_bytes());
            buf[off..off + 32].copy_from_slice(&e);
        }
        self.dev.write_at(&buf, self.cluster_offset(cluster))?;
        self.insert_entry(pdir, &name, 0x10, cluster, 0)
    }

    pub fn remove(&self, path: &str) -> Result<()> {
        let (parent, name) = Self::split_parent(path);
        let (pcluster, _psize, pdir) = self.resolve(&parent)?;
        if !pdir {
            return Err(Error::new(format!("fat: {parent} is not a directory")));
        }
        let pdir = if self.fat_bits == 32 && parent == "/" { self.root_cluster } else { pcluster };
        let entries = self.list_dir_raw(pdir, 0)?;
        let e = entries
            .iter()
            .find(|e| e.name.eq_ignore_ascii_case(&name))
            .cloned()
            .ok_or_else(|| Error::new(format!("fat: {path}: not found")))?;
        if e.is_dir {
            let inner = self.list_dir_raw(e.start_cluster, 0)?;
            if !inner.is_empty() {
                return Err(Error::new(format!("fat: {path}: directory not empty")));
            }
        }
        let (mut data, _) = self.dir_bytes(pdir, 0)?;
        // long-name entries come in reverse order, so assemble them backwards
        let mut lfn_slots: Vec<usize> = Vec::new();
        let mut hits: Vec<usize> = Vec::new();
        for i in (0..data.len().saturating_sub(31)).step_by(32) {
            let sl = &data[i..i + 32];
            if sl[0] == 0 {
                break;
            }
            if sl[11] == 0x0f {
                // long-name fragment (attribute 0x0f also carries the 0x08 bit,
                // so this has to be tested before the volume-label check)
                lfn_slots.push(i);
                continue;
            }
            if sl[0] == 0xe5 || sl[11] & 0x08 != 0 {
                lfn_slots.clear();
                continue;
            }
            let mut a = [0u8; 32];
            a.copy_from_slice(sl);
            let short = Self::slot_name(&a);
            let mut long = String::new();
            for &j in lfn_slots.iter().rev() {
                let e = &data[j..j + 32];
                for (o, l) in [(1usize, 10usize), (14, 12), (28, 4)] {
                    for k in 0..l / 2 {
                        let u = u16::from_le_bytes([e[o + k * 2], e[o + k * 2 + 1]]);
                        if u == 0 || u == 0xffff {
                            continue;
                        }
                        long.push(char::from_u32(u as u32).unwrap_or('?'));
                    }
                }
            }
            let matched = if long.is_empty() {
                short.eq_ignore_ascii_case(&name)
            } else {
                long.eq_ignore_ascii_case(&name) || short.eq_ignore_ascii_case(&name)
            };
            if matched {
                hits.push(i);
                hits.extend(lfn_slots.iter().copied());
                break;
            }
            lfn_slots.clear();
        }
        if hits.is_empty() {
            return Err(Error::new(format!("fat: {path}: not found")));
        }
        for h in hits {
            data[h] = 0xe5;
        }
        self.flush_dir(pdir, &data)?;
        self.free_chain(e.start_cluster)?;
        Ok(())
    }
}

/// Incremental writer for one FAT file. The directory entry is created (or
/// truncated to zero) at begin; clusters are allocated and chained as data
/// arrives, and the entry is updated with the final chain and size on finish.
pub struct FatStream {
    dir_cluster: u32,
    name: String,
    first: Option<u32>,
    last: Option<u32>,
    pending: Vec<u8>,
    size: u64,
    failed: bool,
}

const FAT_STREAM_FLUSH: usize = 1 << 20;

impl Fat {
    pub fn stream_begin(&self, path: &str) -> Result<FatStream> {
        if !self.writable() {
            return Err(Error::new("fat: image is read-only"));
        }
        let (parent, name) = Self::split_parent(path);
        if name.is_empty() {
            return Err(Error::new("fat: bad file name"));
        }
        let (pcluster, _psize, pdir) = self.resolve(&parent)?;
        if !pdir {
            return Err(Error::new(format!("fat: {parent} is not a directory")));
        }
        let pdir = if self.fat_bits == 32 && parent == "/" {
            self.root_cluster
        } else {
            pcluster
        };
        let existing = self.list_dir_raw(pdir, 0)?;
        if let Some(e) = existing
            .iter()
            .find(|e| e.name.eq_ignore_ascii_case(&name))
        {
            if e.is_dir {
                return Err(Error::new(format!("fat: {path} is a directory")));
            }
            // Truncate immediately, like opening a host file with "wb".
            self.update_entry(pdir, &name, 0, 0)?;
            if e.start_cluster >= 2 {
                self.free_chain(e.start_cluster)?;
            }
        } else {
            self.insert_entry(pdir, &name, 0x20, 0, 0)?;
        }
        Ok(FatStream {
            dir_cluster: pdir,
            name,
            first: None,
            last: None,
            pending: Vec::new(),
            size: 0,
            failed: false,
        })
    }

    fn fat_stream_abort_new(&self, st: &mut FatStream) {
        if let Some(first) = st.first.take() {
            let _ = self.free_chain(first);
        }
        st.last = None;
    }

    fn fat_stream_write_aligned(&self, st: &mut FatStream, chunk: &[u8]) -> Result<()> {
        let cs = self.cluster_size as usize;
        if chunk.is_empty() {
            return Ok(());
        }
        if cs == 0 || chunk.len() % cs != 0 {
            return Err(Error::new("fat: internal streaming flush is not cluster aligned"));
        }
        for slice in chunk.chunks(cs) {
            let c = self.alloc_cluster()?;
            if let Some(prev) = st.last {
                if let Err(e) = self.set_fat_entry(prev, c) {
                    let _ = self.free_chain(c);
                    self.fat_stream_abort_new(st);
                    return Err(e);
                }
            } else {
                st.first = Some(c);
            }
            st.last = Some(c);
            if let Err(e) = self.dev.write_at(slice, self.cluster_offset(c)) {
                self.fat_stream_abort_new(st);
                return Err(e);
            }
        }
        Ok(())
    }

    pub fn stream_write(&self, st: &mut FatStream, data: &[u8]) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let new_size = st
            .size
            .checked_add(data.len() as u64)
            .ok_or_else(|| Error::new("fat: file size overflow"))?;
        if new_size > u32::MAX as u64 {
            return Err(Error::new("fat: file exceeds the 4 GiB - 1 byte size limit"));
        }
        st.size = new_size;
        st.pending.extend_from_slice(data);
        let cs = self.cluster_size as usize;
        if cs > 0 && st.pending.len() >= FAT_STREAM_FLUSH {
            let n = (st.pending.len() / cs) * cs;
            if n >= FAT_STREAM_FLUSH {
                let rest = st.pending.split_off(n);
                let chunk = std::mem::replace(&mut st.pending, rest);
                if let Err(e) = self.fat_stream_write_aligned(st, &chunk) {
                    st.failed = true;
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    pub fn stream_abort(&self, mut st: FatStream) {
        self.fat_stream_abort_new(&mut st);
    }

    pub fn stream_finish(&self, mut st: FatStream) -> Result<()> {
        if st.failed {
            self.fat_stream_abort_new(&mut st);
            return Err(Error::new(
                "fat: streaming write failed earlier and was discarded",
            ));
        }
        let cs = self.cluster_size as usize;
        if !st.pending.is_empty() {
            let n = st.pending.len();
            let mut chunk = std::mem::take(&mut st.pending);
            if n % cs != 0 {
                chunk.resize(n + (cs - n % cs), 0);
            }
            if let Err(e) = self.fat_stream_write_aligned(&mut st, &chunk) {
                self.fat_stream_abort_new(&mut st);
                return Err(e);
            }
        }
        let first = st.first.unwrap_or(0);
        if let Err(e) = self.update_entry(st.dir_cluster, &st.name, first, st.size as u32) {
            self.fat_stream_abort_new(&mut st);
            return Err(e);
        }
        st.first = None;
        st.last = None;
        Ok(())
    }
}
