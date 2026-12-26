// SPDX-License-Identifier: GPL-2.0-or-later
//! ISO 9660 / Rock Ridge / Joliet read + rebuild-write support.
//!
//! Like the EROFS writer, every mutation reloads the ISO tree, applies the
//! change, and writes a fresh ISO 9660 image with Rock Ridge (POSIX names,
//! modes, timestamps, symlinks) and Joliet (Unicode names) descriptors.  File
//! data is never compressed and stays plain 2048-byte sectors.

use crate::fs::mkfs::FormatOptions;
use crate::io::*;
use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

const SECTOR: usize = 2048;
const S_IFMT: u16 = 0o170000;
const S_IFDIR: u16 = 0o040000;
const S_IFREG: u16 = 0o100000;
const S_IFLNK: u16 = 0o120000;

#[derive(Clone, Debug)]
pub struct IsoEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size: u64,
    pub mode: u16,
    pub inode: u32,
    pub mtime: u64,
    pub link_target: Option<String>,
    pub(crate) lba: u32,
    pub(crate) data_len: u64,
}

pub struct Iso {
    pub(crate) dev: Arc<dyn BlockDevice>,
    pub volume_id: String,
    pub block_size: u32,
    root_lba: AtomicU32,
    root_size: AtomicU64,
    rr: AtomicBool,
    joliet: AtomicBool,
    has_joliet: AtomicBool,
    pub blocks: AtomicU32,
}

#[derive(Default)]
struct ParsedRr {
    name: Vec<u8>,
    mode: Option<u32>,
    mtime: Option<u64>,
    link: Option<String>,
    sl_seen: bool,
}

fn rd_u32le(b: &[u8]) -> u32 { u32::from_le_bytes([b[0], b[1], b[2], b[3]]) }
fn rd_u32be(b: &[u8]) -> u32 { u32::from_be_bytes([b[0], b[1], b[2], b[3]]) }

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe as i64 * 365 + (yoe / 4) as i64 - (yoe / 100) as i64 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (y + if m <= 2 { 1 } else { 0 }, m, d)
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn timestamp_to_iso7(ts: u64) -> [u8; 7] {
    let secs = ts as i64;
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    [
        (y.clamp(1900, 2155) - 1900) as u8,
        m as u8,
        d as u8,
        (rem / 3600) as u8,
        ((rem % 3600) / 60) as u8,
        (rem % 60) as u8,
        0,
    ]
}

fn iso7_to_timestamp(b: &[u8]) -> u64 {
    if b.len() < 7 { return 0; }
    let y = 1900 + b[0] as i64;
    let m = (b[1] as u32).clamp(1, 12);
    let d = (b[2] as u32).clamp(1, 31);
    let days = days_from_civil(y, m, d);
    let local = days * 86400 + b[3] as i64 * 3600 + b[4] as i64 * 60 + b[5] as i64;
    let off = (b[6] as i8) as i64 * 900;
    (local - off).max(0) as u64
}

fn vol_date(ts: u64) -> [u8; 17] {
    let secs = ts as i64;
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    let s = format!("{:04}{:02}{:02}{:02}{:02}{:02}00", y, m, d, rem / 3600, (rem % 3600) / 60, rem % 60);
    let mut out = [0u8; 17];
    out[..16].copy_from_slice(s.as_bytes());
    out
}

fn record_date(rec: &[u8]) -> [u8; 7] {
    let mut out = [0u8; 7];
    out.copy_from_slice(&rec[18..25]);
    out
}

fn su_offset(rec: &[u8]) -> Option<usize> {
    if rec.len() < 34 { return None; }
    let nl = rec[32] as usize;
    if 33 + nl > rec.len() { return None; }
    let mut o = 33 + nl;
    if nl % 2 == 0 { o += 1; }
    if o < rec.len() { Some(o) } else { None }
}

fn strip_version(mut s: String, trim_trailing_dot: bool) -> String {
    if let Some(i) = s.rfind(';') {
        if i + 1 < s.len() && s[i + 1..].bytes().all(|b| b.is_ascii_digit()) {
            s.truncate(i);
        }
    }
    // Plain ISO 9660 identifiers use a trailing '.' as the extension
    // separator ("README.;1"); Joliet stores real Unicode names, where a
    // trailing dot can be part of the name and must be preserved.
    if trim_trailing_dot {
        while s.ends_with('.') { s.pop(); }
    }
    s
}

fn decode_ucs2(b: &[u8]) -> String {
    let mut units = Vec::with_capacity(b.len() / 2);
    let mut i = 0;
    while i + 1 < b.len() {
        units.push(u16::from_be_bytes([b[i], b[i + 1]]));
        i += 2;
    }
    String::from_utf16_lossy(&units)
}

fn parse_sl_into(e: &[u8], out: &mut String) {
    let mut i = 5usize;
    while i + 2 <= e.len() {
        let flags = e[i];
        let len = e[i + 1] as usize;
        if i + 2 + len > e.len() { break; }
        let data = &e[i + 2..i + 2 + len];
        if flags & 0x01 != 0 {
            // Continuation component: carries no path text.
        } else if flags & 0x08 != 0 {
            if !out.starts_with('/') { out.insert(0, '/'); }
        } else if flags & 0x04 != 0 {
            if out.is_empty() || out.ends_with('/') { out.push_str(".."); } else { out.push_str("/.."); }
        } else if flags & 0x02 != 0 {
            if out.is_empty() || out.ends_with('/') { out.push('.'); } else { out.push_str("/."); }
        } else {
            let c = String::from_utf8_lossy(data);
            if out.is_empty() {
                out.push_str(&c);
            } else if out.ends_with('/') {
                out.push_str(&c);
            } else {
                out.push('/');
                out.push_str(&c);
            }
        }
        i += 2 + len;
    }
}

fn parse_susp_region(region: &[u8], out: &mut ParsedRr, depth: u8, dev: &dyn BlockDevice) -> Result<()> {
    let mut off = 0usize;
    while off + 4 <= region.len() {
        let sig = &region[off..off + 2];
        let len = region[off + 2] as usize;
        if len < 4 || off + len > region.len() { break; }
        let e = &region[off..off + len];
        match sig {
            b"NM" if len >= 5 => out.name.extend_from_slice(&e[5..]),
            b"PX" if len >= 12 => out.mode = Some(rd_u32le(&e[4..8])),
            b"TF" if len >= 6 => {
                let flags = e[4];
                let mut p = 5usize;
                let mut modify = None;
                let mut first = None;
                for bit in 0..7u8 {
                    if flags & (1 << bit) != 0 {
                        if p + 7 > e.len() { break; }
                        let ts = iso7_to_timestamp(&e[p..p + 7]);
                        if first.is_none() { first = Some(ts); }
                        if bit == 2 { modify = Some(ts); }
                        p += 7;
                    }
                }
                if let Some(ts) = modify.or(first) { out.mtime = Some(ts); }
            }
            b"SL" if len >= 5 => {
                out.sl_seen = true;
                let cur = out.link.get_or_insert_with(String::new);
                parse_sl_into(e, cur);
            }
            b"CE" if len >= 28 && depth < 4 => {
                let bl = rd_u32le(&e[4..8]);
                let bl_be = rd_u32be(&e[8..12]);
                let coff = rd_u32le(&e[12..16]);
                let coff_be = rd_u32be(&e[16..20]);
                let clen = rd_u32le(&e[20..24]);
                let clen_be = rd_u32be(&e[24..28]);
                if bl != bl_be || coff != coff_be || clen != clen_be {
                    return Err(Error::new("iso9660: inconsistent SUSP CE field"));
                }
                let clen = clen as usize;
                if clen > 0 {
                    if clen > 1 << 20 {
                        return Err(Error::new("iso9660: SUSP CE continuation area is too large"));
                    }
                    let off = (bl as u64)
                        .checked_mul(SECTOR as u64)
                        .and_then(|v| v.checked_add(coff as u64))
                        .ok_or_else(|| Error::new("iso9660: SUSP CE continuation offset overflows"))?;
                    let end = off
                        .checked_add(clen as u64)
                        .ok_or_else(|| Error::new("iso9660: SUSP CE continuation length overflows"))?;
                    if end > dev.size() {
                        return Err(Error::new("iso9660: SUSP CE continuation area is outside the image"));
                    }
                    let mut buf = vec![0u8; clen];
                    dev.read_at(&mut buf, off)?;
                    parse_susp_region(&buf, out, depth + 1, dev)?;
                }
            }
            _ => {}
        }
        off += len;
    }
    Ok(())
}

fn has_rr_record(rec: &[u8]) -> bool {
    let Some(mut off) = su_offset(rec) else { return false };
    while off + 4 <= rec.len() {
        let sig = &rec[off..off + 2];
        let len = rec[off + 2] as usize;
        if len < 4 || off + len > rec.len() { return false; }
        if matches!(sig, b"SP" | b"RR" | b"PX" | b"NM" | b"TF" | b"SL") { return true; }
        if sig == b"CE" { return true; }
        off += len;
    }
    false
}

fn parse_root_record(rec: &[u8]) -> Result<(u32, u64)> {
    if rec.len() < 34 || rec[25] & 0x02 == 0 {
        return Err(Error::new("iso9660: bad root directory record"));
    }
    Ok((rd_u32le(&rec[2..6]), rd_u32le(&rec[10..14]) as u64))
}

impl Iso {
    pub fn open(dev: Arc<dyn BlockDevice>) -> Result<Iso> {
        let mut sec16 = vec![0u8; SECTOR];
        dev.read_at(&mut sec16, 16 * SECTOR as u64)?;
        if &sec16[1..6] != b"CD001" || sec16[0] != 1 {
            return Err(Error::new("iso9660: missing primary volume descriptor at sector 16"));
        }
        let lbs_le = u16::from_le_bytes([sec16[128], sec16[129]]) as u32;
        let lbs_be = u16::from_be_bytes([sec16[130], sec16[131]]) as u32;
        if lbs_le != lbs_be {
            return Err(Error::new("iso9660: inconsistent logical block size field"));
        }
        if lbs_le != SECTOR as u32 {
            return Err(Error::new(format!(
                "iso9660: unsupported logical block size {lbs_le} (only 2048-byte sectors are supported)"
            )));
        }
        let volume_id = String::from_utf8_lossy(&sec16[40..72]).trim_end_matches([' ', '\0']).to_string();
        let (pvd_lba, pvd_size) = parse_root_record(&sec16[156..190])?;
        let mut joliet_root: Option<(u32, u64)> = None;
        for s in 16..80u64 {
            let mut vd = vec![0u8; SECTOR];
            dev.read_at(&mut vd, s * SECTOR as u64)?;
            if &vd[1..6] != b"CD001" { break; }
            match vd[0] {
                2 if vd[88..90] == *b"%/" => {
                    joliet_root = Some(parse_root_record(&vd[156..190])?);
                }
                255 => break,
                _ => {}
            }
        }
        // Determine whether the primary tree carries Rock Ridge: look at the
        // first directory record (".") of the root directory.
        let mut rr = false;
        let mut first = vec![0u8; SECTOR];
        dev.read_at(&mut first, pvd_lba as u64 * SECTOR as u64)?;
        let len = first[0] as usize;
        if len >= 34 && len <= SECTOR && first[32] <= 1 {
            rr = has_rr_record(&first[..len]);
        }
        let (lba, size, joliet) = if rr {
            (pvd_lba, pvd_size, false)
        } else if let Some((l, s)) = joliet_root {
            (l, s, true)
        } else {
            (pvd_lba, pvd_size, false)
        };
        let blocks = (dev.size() / SECTOR as u64) as u32;
        Ok(Iso {
            dev,
            volume_id,
            block_size: 2048,
            root_lba: AtomicU32::new(lba),
            root_size: AtomicU64::new(size),
            rr: AtomicBool::new(rr),
            joliet: AtomicBool::new(joliet),
            has_joliet: AtomicBool::new(joliet_root.is_some()),
            blocks: AtomicU32::new(blocks),
        })
    }

    fn read_at(&self, off: u64, len: usize) -> Result<Vec<u8>> {
        let mut b = vec![0u8; len];
        self.dev.read_at(&mut b, off)?;
        Ok(b)
    }

    fn parse_rr(&self, rec: &[u8]) -> Result<ParsedRr> {
        let mut out = ParsedRr::default();
        if let Some(off) = su_offset(rec) {
            parse_susp_region(&rec[off..], &mut out, 0, self.dev.as_ref())?;
        }
        Ok(out)
    }

    fn parse_dir_record(&self, rec: &[u8], parent: &str) -> Result<Option<IsoEntry>> {
        if rec.len() < 34 || rec[0] as usize != rec.len() {
            return Err(Error::new("iso9660: malformed directory record"));
        }
        if rec[25] & 0x80 != 0 {
            return Err(Error::new("iso9660: multi-extent files are not supported"));
        }
        if rec[26] != 0 || rec[27] != 0 {
            return Err(Error::new("iso9660: interleaved files are not supported"));
        }
        let nl = rec[32] as usize;
        if 33 + nl > rec.len() {
            return Err(Error::new("iso9660: truncated directory identifier"));
        }
        let id = &rec[33..33 + nl];
        if nl == 1 && (id[0] == 0 || id[0] == 1) { return Ok(None); }
        let rr_mode = self.rr.load(Ordering::Relaxed);
        let joliet_mode = self.joliet.load(Ordering::Relaxed);
        let rr = if rr_mode { self.parse_rr(rec)? } else { ParsedRr::default() };
        let name = if rr_mode && !rr.name.is_empty() {
            String::from_utf8_lossy(&rr.name).to_string()
        } else if joliet_mode {
            strip_version(decode_ucs2(id), false)
        } else {
            strip_version(String::from_utf8_lossy(id).to_string(), true)
        };
        if name.is_empty() || name.contains('/') {
            return Err(Error::new("iso9660: invalid entry name"));
        }
        let is_dir = rec[25] & 0x02 != 0;
        let lba = rd_u32le(&rec[2..6]).saturating_add(rec[1] as u32);
        let data_len = rd_u32le(&rec[10..14]) as u64;
        let mtime = rr.mtime.unwrap_or_else(|| iso7_to_timestamp(&record_date(rec)));
        let is_symlink = !is_dir && rr.sl_seen && rr.link.is_some();
        let default_mode = if is_dir { S_IFDIR | 0o755 } else { S_IFREG | 0o644 };
        let mut mode = rr.mode.map(|m| m as u16).unwrap_or(default_mode);
        if mode & S_IFMT == 0 { mode = (mode & 0o7777) | if is_dir { S_IFDIR } else if is_symlink { S_IFLNK } else { S_IFREG }; }
        if is_symlink && mode & S_IFMT != S_IFLNK { mode = (mode & 0o7777) | S_IFLNK; }
        let link_target = if is_symlink { rr.link.clone() } else { None };
        let size = if let Some(t) = &link_target { t.len() as u64 } else { data_len };
        let path = if parent == "/" { format!("/{name}") } else { format!("{parent}/{name}") };
        Ok(Some(IsoEntry {
            name, path, is_dir, is_symlink, size, mode,
            inode: lba, mtime, link_target, lba, data_len,
        }))
    }

    fn parse_dir_at(&self, lba: u32, size: u64, parent: &str) -> Result<Vec<IsoEntry>> {
        if size > 64 * 1024 * 1024 {
            return Err(Error::new("iso9660: directory is unexpectedly large"));
        }
        let size_usize = size as usize;
        let data = self.read_at(lba as u64 * SECTOR as u64, size_usize)?;
        let mut out = Vec::new();
        let mut pos = 0usize;
        while pos < data.len() {
            let sec_start = pos;
            let sec_end = ((pos / SECTOR) + 1) * SECTOR;
            let mut o = sec_start;
            while o < sec_end && o < data.len() {
                let len = data[o] as usize;
                if len == 0 { break; }
                if len < 34 || o + len > sec_end || o + len > data.len() {
                    return Err(Error::new("iso9660: directory record crosses sector boundary"));
                }
                if let Some(e) = self.parse_dir_record(&data[o..o + len], parent)? {
                    out.push(e);
                }
                o += len;
            }
            pos = sec_end;
        }
        Ok(out)
    }

    fn root_entry(&self) -> Result<IsoEntry> {
        let lba = self.root_lba.load(Ordering::Relaxed);
        let size = self.root_size.load(Ordering::Relaxed);
        let data = self.read_at(lba as u64 * SECTOR as u64, SECTOR)?;
        let len = data[0] as usize;
        let mut mode = S_IFDIR | 0o755;
        let mut mtime = 0u64;
        if len >= 34 && len <= SECTOR && data[25] & 0x02 != 0 && data[32] == 1 && data[33] == 0 {
            if self.rr.load(Ordering::Relaxed) {
                let rr = self.parse_rr(&data[..len])?;
                if let Some(m) = rr.mode { mode = m as u16; }
                if let Some(t) = rr.mtime { mtime = t; }
            }
            mtime = if mtime == 0 { iso7_to_timestamp(&record_date(&data[..len])) } else { mtime };
        }
        Ok(IsoEntry {
            name: String::new(), path: "/".to_string(), is_dir: true, is_symlink: false,
            size, mode, inode: lba, mtime, link_target: None, lba, data_len: size,
        })
    }

    fn lookup(&self, path: &str) -> Result<IsoEntry> {
        let mut cur = self.root_entry()?;
        for comp in path.split('/').filter(|c| !c.is_empty() && *c != ".") {
            if comp == ".." { return Err(Error::new("iso9660: '..' is not allowed in lookup")); }
            if !cur.is_dir {
                return Err(Error::new(format!("iso9660: not a directory: {}", cur.path)));
            }
            let ents = self.parse_dir_at(cur.lba, cur.data_len, &cur.path)?;
            cur = ents
                .into_iter()
                .find(|e| e.name == comp)
                .ok_or_else(|| Error::new(format!("iso9660: not found: {path}")))?;
        }
        Ok(cur)
    }

    pub fn list(&self, path: &str) -> Result<Vec<IsoEntry>> {
        let e = self.lookup(path)?;
        if !e.is_dir { return Err(Error::new(format!("iso9660: not a directory: {path}"))); }
        self.parse_dir_at(e.lba, e.data_len, &e.path)
    }

    pub fn stat(&self, path: &str) -> Result<IsoEntry> {
        self.lookup(path)
    }

    pub fn readlink(&self, path: &str) -> Result<String> {
        let e = self.lookup(path)?;
        e.link_target.ok_or_else(|| Error::new(format!("iso9660: not a symlink: {path}")))
    }

    pub fn read_range(&self, path: &str, offset: u64, len: usize) -> Result<Vec<u8>> {
        let e = self.lookup(path)?;
        if e.is_dir { return Err(Error::new(format!("iso9660: {path} is a directory"))); }
        if offset >= e.data_len || len == 0 { return Ok(Vec::new()); }
        let want = len.min((e.data_len - offset) as usize);
        let mut buf = vec![0u8; want];
        self.dev.read_at(&mut buf, e.lba as u64 * SECTOR as u64 + offset)?;
        Ok(buf)
    }

    pub fn read_file(&self, path: &str) -> Result<Vec<u8>> {
        let e = self.lookup(path)?;
        if e.is_dir { return Err(Error::new(format!("iso9660: {path} is a directory"))); }
        self.read_range(path, 0, e.data_len as usize)
    }

    pub fn info(&self) -> Vec<(String, String)> {
        vec![
            ("type".into(), "iso9660".into()),
            ("block_size".into(), self.block_size.to_string()),
            ("blocks".into(), self.blocks.load(Ordering::Relaxed).to_string()),
            ("volume_id".into(), self.volume_id.clone()),
            ("rock_ridge".into(), self.rr.load(Ordering::Relaxed).to_string()),
            ("joliet".into(), (self.has_joliet.load(Ordering::Relaxed) || self.joliet.load(Ordering::Relaxed)).to_string()),
        ]
    }
}

// ---------------------------------------------------------------------------
// Writer: rebuild the complete tree into a fresh ISO 9660 image.
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind { Dir, File, Symlink }

#[derive(Clone, Debug)]
struct Node {
    name: String,
    kind: Kind,
    mode: u16,
    mtime: u64,
    data: Vec<u8>,
    children: BTreeMap<String, Node>,
}

impl Node {
    fn dir(name: &str, mtime: u64) -> Node {
        Node { name: name.to_string(), kind: Kind::Dir, mode: S_IFDIR | 0o755, mtime, data: Vec::new(), children: BTreeMap::new() }
    }
    fn is_dir(&self) -> bool { self.kind == Kind::Dir }
}

fn split_path(path: &str) -> Result<Vec<&str>> {
    let mut out = Vec::new();
    for c in path.split('/') {
        if c.is_empty() || c == "." { continue; }
        if c == ".." { return Err(Error::new(format!("iso9660: '..' is not allowed in path {path}"))); }
        if c.as_bytes().contains(&0) { return Err(Error::new("iso9660: file name contains NUL")); }
        out.push(c);
    }
    if out.iter().any(|c| c.len() > 255) { return Err(Error::new("iso9660: file name is longer than 255 bytes")); }
    Ok(out)
}

fn load_node(fs: &Iso, path: &str, st: &IsoEntry) -> Result<Node> {
    let kind = if st.is_dir {
        Kind::Dir
    } else if st.is_symlink {
        Kind::Symlink
    } else {
        if st.mode & S_IFMT != S_IFREG && st.mode & S_IFMT != 0 {
            return Err(Error::new(format!("iso9660: {path} has unsupported inode type {:#o}", st.mode & S_IFMT)));
        }
        Kind::File
    };
    let mut node = Node { name: st.name.clone(), kind: kind.clone(), mode: st.mode, mtime: st.mtime, data: Vec::new(), children: BTreeMap::new() };
    if kind == Kind::Dir {
        let mut children = fs.list(path)?;
        children.sort_by(|a, b| a.name.cmp(&b.name));
        for e in children {
            let child_path = e.path.clone();
            let child = load_node(fs, &child_path, &e)?;
            node.children.insert(e.name.clone(), child);
        }
    } else if kind == Kind::Symlink {
        let target = st.link_target.clone().ok_or_else(|| Error::new(format!("iso9660: {path} has no symlink target")))?;
        node.data = target.into_bytes();
    } else {
        node.data = fs.read_file(path)?;
    }
    Ok(node)
}

fn load_tree(fs: &Iso) -> Result<Node> {
    let st = fs.stat("/")?;
    let mut root = load_node(fs, "/", &st)?;
    root.name.clear();
    Ok(root)
}

fn get_dir_mut<'a>(root: &'a mut Node, comps: &[&str]) -> Result<&'a mut Node> {
    let mut cur = root;
    for comp in comps {
        let next = cur.children.get_mut(*comp).ok_or_else(|| Error::new(format!("iso9660: not found: {}", comps.join("/"))))?;
        if !next.is_dir() { return Err(Error::new(format!("iso9660: {} is not a directory", comps.join("/")))); }
        cur = next;
    }
    Ok(cur)
}

fn split_parent(path: &str) -> Result<(Vec<&str>, String)> {
    let mut comps = split_path(path)?;
    let name = comps.pop().ok_or_else(|| Error::new(format!("iso9660: cannot operate on the root directory: {path}")))?.to_string();
    Ok((comps, name))
}

fn new_file_mode(mode: Option<u16>, existing: Option<u16>) -> u16 {
    S_IFREG | (mode.or_else(|| existing.map(|m| m & 0o7777)).unwrap_or(0o644) & 0o7777)
}

impl Iso {
    pub fn is_writable(&self) -> bool { self.dev.writable() }

    fn mutate<F>(&self, op: F) -> Result<()>
    where F: FnOnce(&mut Node) -> Result<()> {
        if !self.dev.writable() { return Err(Error::new("iso9660: filesystem is read-only")); }
        let mut root = load_tree(self)?;
        op(&mut root)?;
        self.write_tree(&root)
    }

    pub fn create_file_with(&self, path: &str, data: &[u8], mode: Option<u16>, mtime: Option<u32>) -> Result<()> {
        let (parents, name) = split_parent(path)?;
        self.mutate(|root| {
            let dir = get_dir_mut(root, &parents)?;
            if dir.children.get(&name).map_or(false, |n| n.is_dir()) {
                return Err(Error::new(format!("iso9660: {path} is a directory")));
            }
            let existing_mode = dir.children.get(&name).map(|n| n.mode);
            let node = Node {
                name: name.clone(), kind: Kind::File, mode: new_file_mode(mode, existing_mode),
                mtime: mtime.map(|m| m as u64).unwrap_or_else(now_secs), data: data.to_vec(), children: BTreeMap::new(),
            };
            dir.children.insert(name.clone(), node);
            Ok(())
        })
    }

    pub fn mkdir_with(&self, path: &str, mode: Option<u16>, mtime: Option<u32>) -> Result<()> {
        let (parents, name) = split_parent(path)?;
        self.mutate(|root| {
            let dir = get_dir_mut(root, &parents)?;
            if dir.children.contains_key(&name) { return Err(Error::new(format!("iso9660: {path}: already exists"))); }
            let mut node = Node::dir(&name, mtime.map(|m| m as u64).unwrap_or_else(now_secs));
            if let Some(m) = mode { node.mode = S_IFDIR | (m & 0o7777); }
            dir.children.insert(name.clone(), node);
            Ok(())
        })
    }

    pub fn remove(&self, path: &str) -> Result<()> {
        let (parents, name) = split_parent(path)?;
        self.mutate(|root| {
            let dir = get_dir_mut(root, &parents)?;
            let node = dir.children.get(&name).ok_or_else(|| Error::new(format!("iso9660: not found: {path}")))?;
            if node.is_dir() && !node.children.is_empty() { return Err(Error::new(format!("iso9660: {path}: directory not empty"))); }
            dir.children.remove(&name);
            Ok(())
        })
    }

    pub fn rename(&self, src: &str, dst: &str) -> Result<()> {
        let (sparents, sname) = split_parent(src)?;
        let (dparents, dname) = split_parent(dst)?;
        if sparents == dparents && sname == dname {
            return Ok(());
        }
        if dparents.len() >= sparents.len() && dparents[..sparents.len()] == sparents[..]
            && dparents.get(sparents.len()).map(|s| *s == sname).unwrap_or(false) {
            return Err(Error::new(format!("iso9660: cannot move {src} into its own subtree")));
        }
        self.mutate(|root| {
            let src_is_dir = {
                let sdir = get_dir_mut(root, &sparents)?;
                sdir.children.get(&sname).ok_or_else(|| Error::new(format!("iso9660: not found: {src}")))?.is_dir()
            };
            {
                let ddir = get_dir_mut(root, &dparents)?;
                if let Some(existing) = ddir.children.get(&dname) {
                    if existing.is_dir() {
                        if !src_is_dir { return Err(Error::new(format!("iso9660: {dst}: is a directory"))); }
                        if !existing.children.is_empty() { return Err(Error::new(format!("iso9660: {dst}: directory not empty"))); }
                    } else if src_is_dir {
                        return Err(Error::new(format!("iso9660: {dst}: not a directory")));
                    }
                }
            }
            let mut node = { let sdir = get_dir_mut(root, &sparents)?; sdir.children.remove(&sname).unwrap() };
            node.name = dname.clone();
            let ddir = get_dir_mut(root, &dparents)?;
            ddir.children.insert(dname.clone(), node);
            Ok(())
        })
    }

    pub fn set_meta(&self, path: &str, mode: Option<u16>, mtime: Option<u32>) -> Result<()> {
        let comps = split_path(path)?;
        self.mutate(|root| {
            let node = if comps.is_empty() {
                root
            } else {
                let (parents, name) = comps.split_at(comps.len() - 1);
                get_dir_mut(root, parents)?.children.get_mut(name[0]).ok_or_else(|| Error::new(format!("iso9660: not found: {path}")))?
            };
            if let Some(m) = mode { node.mode = (node.mode & S_IFMT) | (m & 0o7777); }
            if let Some(mt) = mtime { node.mtime = mt as u64; }
            Ok(())
        })
    }

    pub fn symlink_with(&self, path: &str, target: &str, mode: Option<u16>, mtime: Option<u32>) -> Result<()> {
        let (parents, name) = split_parent(path)?;
        self.mutate(|root| {
            let dir = get_dir_mut(root, &parents)?;
            if dir.children.get(&name).map_or(false, |n| n.is_dir()) { return Err(Error::new(format!("iso9660: {path} is a directory"))); }
            let node = Node {
                name: name.clone(), kind: Kind::Symlink,
                mode: S_IFLNK | (mode.unwrap_or(0o777) & 0o7777),
                mtime: mtime.map(|m| m as u64).unwrap_or_else(now_secs),
                data: target.as_bytes().to_vec(), children: BTreeMap::new(),
            };
            dir.children.insert(name.clone(), node);
            Ok(())
        })
    }

    pub fn truncate(&self, path: &str, size: u64) -> Result<()> {
        let comps = split_path(path)?;
        let new_len = usize::try_from(size).map_err(|_| Error::new(format!("iso9660: {path}: size {size} is too large")))?;
        self.mutate(|root| {
            if comps.is_empty() { return Err(Error::new("iso9660: cannot truncate the root directory")); }
            let (parents, name) = comps.split_at(comps.len() - 1);
            let node = get_dir_mut(root, parents)?.children.get_mut(name[0]).ok_or_else(|| Error::new(format!("iso9660: not found: {path}")))?;
            if node.kind != Kind::File { return Err(Error::new(format!("iso9660: {path} is not a regular file"))); }
            if new_len < node.data.len() {
                node.data.truncate(new_len);
            } else if new_len > node.data.len() {
                node.data.try_reserve(new_len - node.data.len()).map_err(|_| Error::new(format!("iso9660: {path}: out of memory")))?;
                node.data.resize(new_len, 0);
            }
            node.mtime = now_secs();
            Ok(())
        })
    }

    fn write_tree(&self, root: &Node) -> Result<()> {
        let old_size = self.dev.size();
        let dev_sectors = old_size.div_ceil(SECTOR as u64) as u32;
        let (buf, root_lba, root_size) = encode_iso(root, &self.volume_id, dev_sectors)?;
        let final_size = (buf.len() as u64).max(old_size);
        if final_size > old_size {
            self.dev.ensure_len(final_size)?;
        }
        self.dev.write_at(&buf, 0)?;
        // Scrub deleted file data left beyond the new image extent (the device
        // may be a fixed-size container such as qcow2, so zero instead of
        // relying on truncate).
        if final_size > buf.len() as u64 {
            zero_range(self.dev.as_ref(), buf.len() as u64, final_size)?;
        }
        self.root_lba.store(root_lba, Ordering::Relaxed);
        self.root_size.store(root_size, Ordering::Relaxed);
        self.rr.store(true, Ordering::Relaxed);
        self.joliet.store(false, Ordering::Relaxed);
        self.has_joliet.store(true, Ordering::Relaxed);
        self.blocks.store(final_size.div_ceil(SECTOR as u64) as u32, Ordering::Relaxed);
        Ok(())
    }
}

#[derive(Clone)]
struct Flat<'a> {
    node: &'a Node,
    parent: Option<usize>,
    pvd_name: Vec<u8>,
    joliet_name: Vec<u8>,
    pvd_dir_lba: u32,
    joliet_dir_lba: u32,
    pvd_dir_size: u64,
    joliet_dir_size: u64,
    file_lba: u32,
}

fn sanitize(s: &str) -> String {
    s.chars().map(|c| {
        let u = c.to_ascii_uppercase();
        if u.is_ascii_alphanumeric() || u == '_' { u } else { '_' }
    }).collect()
}

fn unique_iso_name(base: &str, ext: &str, used: &mut HashSet<String>) -> String {
    let mut n = 1u32;
    loop {
        let suffix = if n == 1 { String::new() } else { n.to_string() };
        let keep = 8usize.saturating_sub(suffix.len()).max(1);
        let mut b: String = base.chars().take(keep).collect();
        if b.is_empty() { b.push('F'); }
        b.push_str(&suffix);
        let cand = if ext.is_empty() { b } else { format!("{b}.{ext}") };
        if used.insert(cand.clone()) { return cand; }
        n += 1;
    }
}

fn make_pvd_name(name: &str, is_dir: bool, used: &mut HashSet<String>) -> String {
    if is_dir {
        let mut base = sanitize(name);
        base.truncate(8);
        if base.is_empty() { base.push_str("DIR"); }
        return unique_iso_name(&base, "", used);
    }
    let (raw_base, raw_ext) = match name.rsplit_once('.') {
        Some((b, e)) if !b.is_empty() => (b, e),
        _ => (name, ""),
    };
    let mut base = sanitize(raw_base);
    base.truncate(8);
    if base.is_empty() { base.push_str("FILE"); }
    let mut ext = sanitize(raw_ext);
    ext.truncate(3);
    let n = unique_iso_name(&base, &ext, used);
    format!("{n};1")
}

fn truncate_utf16(mut units: Vec<u16>, max: usize) -> Vec<u16> {
    if units.len() > max {
        units.truncate(max);
        // Never leave a lone high surrogate after cutting a surrogate pair.
        if units.last().map_or(false, |&u| (0xD800..=0xDBFF).contains(&u)) {
            units.pop();
        }
    }
    units
}

fn make_joliet_name(name: &str, is_dir: bool) -> Vec<u8> {
    let mut units: Vec<u16> = name.encode_utf16().collect();
    let max = if is_dir { 64 } else { 62 };
    units = truncate_utf16(units, max);
    if units.is_empty() { units = "FILE".encode_utf16().collect(); }
    if !is_dir { units.extend(";1".encode_utf16()); }
    let mut out = Vec::with_capacity(units.len() * 2);
    for u in units { out.extend_from_slice(&u.to_be_bytes()); }
    out
}

fn flatten<'a>(node: &'a Node, parent: Option<usize>, pvd_name: Vec<u8>, joliet_name: Vec<u8>, out: &mut Vec<Flat<'a>>) -> Result<usize> {
    let idx = out.len();
    out.push(Flat {
        node, parent, pvd_name, joliet_name,
        pvd_dir_lba: 0, joliet_dir_lba: 0, pvd_dir_size: 0, joliet_dir_size: 0, file_lba: 0,
    });
    if node.is_dir() {
        let mut used = HashSet::new();
        let mut kids: Vec<&Node> = node.children.values().collect();
        kids.sort_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));
        for c in kids {
            let pn = make_pvd_name(&c.name, c.is_dir(), &mut used);
            let jn = make_joliet_name(&c.name, c.is_dir());
            flatten(c, Some(idx), pn.into_bytes(), jn, out)?;
        }
    }
    Ok(idx)
}

fn make_susp_node(node: &Node, is_root_dot: bool, is_dot: bool, is_dotdot: bool) -> Result<Vec<u8>> {
    let mut w = Vec::new();
    if is_root_dot {
        w.extend_from_slice(&[b'S', b'P', 7, 1, 0xBE, 0xEF, 0]);
        // Rock Ridge Extensions Reference: pycdlib and other strict readers
        // require an ER record before trusting the other SUSP entries.
        let ext_id = b"RRIP_1991A";
        let ext_des = b"ROCK RIDGE";
        let ext_src = b"SUSP";
        let er_len = 8 + ext_id.len() + ext_des.len() + ext_src.len();
        w.extend_from_slice(&[b'E', b'R', er_len as u8, 1,
            ext_id.len() as u8, ext_des.len() as u8, ext_src.len() as u8, 1]);
        w.extend_from_slice(ext_id);
        w.extend_from_slice(ext_des);
        w.extend_from_slice(ext_src);
    }
    let child = !is_dot && !is_dotdot;
    let mut rr_flags = 0x01 | 0x80; // PX | TF
    if child {
        rr_flags |= 0x08; // NM
        if node.kind == Kind::Symlink { rr_flags |= 0x04; } // SL
    }
    w.extend_from_slice(&[b'R', b'R', 5, 1, rr_flags]);
    if child {
        let nb = node.name.as_bytes();
        if nb.len() > 250 { return Err(Error::new(format!("iso9660: name too long for a directory record: {}", node.name))); }
        w.extend_from_slice(&[b'N', b'M', (5 + nb.len()) as u8, 1, 0]);
        w.extend_from_slice(nb);
    }
    let px_len: u8 = 44;
    w.extend_from_slice(&[b'P', b'X', px_len, 1]);
    let mode = node.mode as u32;
    w.extend_from_slice(&mode.to_le_bytes());
    w.extend_from_slice(&mode.to_be_bytes());
    let nlink: u32 = 1;
    w.extend_from_slice(&nlink.to_le_bytes());
    w.extend_from_slice(&nlink.to_be_bytes());
    for _ in 0..3u8 { // uid, gid, serial
        w.extend_from_slice(&0u32.to_le_bytes());
        w.extend_from_slice(&0u32.to_be_bytes());
    }
    if child && node.kind == Kind::Symlink {
        let target = String::from_utf8_lossy(&node.data);
        let mut comps: Vec<u8> = Vec::new();
        if target.is_empty() {
            return Err(Error::new("iso9660: empty symlink target"));
        }
        if target.starts_with('/') {
            comps.extend_from_slice(&[0x08, 0]);
        }
        for c in target.split('/').filter(|s| !s.is_empty()) {
            let (flags, bytes): (u8, &[u8]) = if c == ".." { (0x04, &[]) } else if c == "." { (0x02, &[]) } else { (0, c.as_bytes()) };
            if bytes.len() > 250 { return Err(Error::new("iso9660: symlink component too long")); }
            comps.push(flags);
            comps.push(bytes.len() as u8);
            comps.extend_from_slice(bytes);
        }
        if comps.len() + 9 > 240 {
            return Err(Error::new("iso9660: symlink target too long for a directory record"));
        }
        w.extend_from_slice(&[b'S', b'L', (5 + comps.len()) as u8, 1, 0]);
        w.extend_from_slice(&comps);
    }
    let t = timestamp_to_iso7(node.mtime);
    w.extend_from_slice(&[b'T', b'F', 12, 1, 0x04]); // modify timestamp
    w.extend_from_slice(&t);
    w.extend_from_slice(&[b'S', b'T', 4, 1]);
    Ok(w)
}

fn rec_len_for(id_len: usize, susp_len: usize) -> Result<usize> {
    let mut n = 33 + id_len + if id_len % 2 == 0 { 1 } else { 0 } + susp_len;
    if n % 2 == 1 { n += 1; }
    if n > 255 { return Err(Error::new("iso9660: directory record exceeds 255 bytes (name too long)")); }
    Ok(n)
}

fn make_dr(id: &[u8], extent: u32, size: u64, is_dir: bool, mtime: u64, susp: &[u8]) -> Result<Vec<u8>> {
    if size > u32::MAX as u64 { return Err(Error::new("iso9660: file too large (4 GiB limit)")); }
    let id_len = id.len();
    let mut v = Vec::with_capacity(33 + id_len + 2 + susp.len());
    v.resize(33 + id_len, 0);
    v.push(0); // placeholder for padding / record len fixup
    v.truncate(33 + id_len);
    if id_len % 2 == 0 { v.push(0); }
    v.extend_from_slice(susp);
    if v.len() % 2 == 1 { v.push(0); }
    if v.len() > 255 { return Err(Error::new("iso9660: directory record exceeds 255 bytes")); }
    v[0] = v.len() as u8;
    v[1] = 0;
    v[2..6].copy_from_slice(&extent.to_le_bytes());
    v[6..10].copy_from_slice(&extent.to_be_bytes());
    v[10..14].copy_from_slice(&(size as u32).to_le_bytes());
    v[14..18].copy_from_slice(&(size as u32).to_be_bytes());
    let dt = timestamp_to_iso7(mtime);
    v[18..25].copy_from_slice(&dt);
    v[25] = if is_dir { 0x02 } else { 0x00 };
    v[26] = 0;
    v[27] = 0;
    v[28..30].copy_from_slice(&1u16.to_le_bytes());
    v[30..32].copy_from_slice(&1u16.to_be_bytes());
    v[32] = id_len as u8;
    v[33..33 + id_len].copy_from_slice(id);
    Ok(v)
}

fn dir_entries_pvd(flats: &[Flat<'_>], idx: usize) -> Result<Vec<(Vec<u8>, u32, u64, bool, u64, Vec<u8>)>> {
    let f = &flats[idx];
    let mut out = Vec::new();
    let dot_susp = make_susp_node(f.node, idx == 0, true, false)?;
    out.push((vec![0u8], f.pvd_dir_lba, f.pvd_dir_size, true, f.node.mtime, dot_susp));
    let pf = match f.parent { Some(p) => &flats[p], None => &flats[idx] };
    let dd_susp = make_susp_node(pf.node, false, false, true)?;
    out.push((vec![1u8], pf.pvd_dir_lba, pf.pvd_dir_size, true, pf.node.mtime, dd_susp));
    let mut kids: Vec<usize> = (0..flats.len()).filter(|&i| flats[i].parent == Some(idx)).collect();
    kids.sort_by(|&a, &b| flats[a].pvd_name.cmp(&flats[b].pvd_name));
    for c in kids {
        let cf = &flats[c];
        let susp = make_susp_node(cf.node, false, false, false)?;
        let (ext, sz, is_dir) = if cf.node.is_dir() {
            (cf.pvd_dir_lba, cf.pvd_dir_size, true)
        } else {
            (if cf.node.data.is_empty() { 0 } else { cf.file_lba }, cf.node.data.len() as u64, false)
        };
        out.push((cf.pvd_name.clone(), ext, sz, is_dir, cf.node.mtime, susp));
    }
    Ok(out)
}

fn dir_entries_joliet(flats: &[Flat<'_>], idx: usize) -> Vec<(Vec<u8>, u32, u64, bool, u64)> {
    let f = &flats[idx];
    let mut out = Vec::new();
    out.push((vec![0u8], f.joliet_dir_lba, f.joliet_dir_size, true, f.node.mtime));
    let pf = match f.parent { Some(p) => &flats[p], None => f };
    out.push((vec![1u8], pf.joliet_dir_lba, pf.joliet_dir_size, true, pf.node.mtime));
    let mut kids: Vec<usize> = (0..flats.len()).filter(|&i| flats[i].parent == Some(idx)).collect();
    kids.sort_by(|&a, &b| flats[a].joliet_name.cmp(&flats[b].joliet_name));
    for c in kids {
        let cf = &flats[c];
        let (ext, sz, is_dir) = if cf.node.is_dir() {
            (cf.joliet_dir_lba, cf.joliet_dir_size, true)
        } else {
            (if cf.node.data.is_empty() { 0 } else { cf.file_lba }, cf.node.data.len() as u64, false)
        };
        out.push((cf.joliet_name.clone(), ext, sz, is_dir, cf.node.mtime));
    }
    out
}

fn pack_dir_records(records: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cur = vec![0u8; SECTOR];
    let mut off = 0usize;
    for r in records {
        if off + r.len() > SECTOR {
            out.extend_from_slice(&cur);
            cur = vec![0u8; SECTOR];
            off = 0;
        }
        cur[off..off + r.len()].copy_from_slice(r);
        off += r.len();
    }
    out.extend_from_slice(&cur);
    out
}

fn dir_size_for_lens(lens: &[usize]) -> usize {
    let mut sectors = 1usize;
    let mut off = 0usize;
    for l in lens {
        if off + *l > SECTOR { sectors += 1; off = 0; }
        off += *l;
    }
    sectors * SECTOR
}

fn write_both_u32(v: &mut [u8], off: usize, x: u32) {
    v[off..off + 4].copy_from_slice(&x.to_le_bytes());
    v[off + 4..off + 8].copy_from_slice(&x.to_be_bytes());
}
fn write_both_u16(v: &mut [u8], off: usize, x: u16) {
    v[off..off + 2].copy_from_slice(&x.to_le_bytes());
    v[off + 2..off + 4].copy_from_slice(&x.to_be_bytes());
}
fn fill_space(v: &mut [u8]) { v.fill(b' '); }

fn root_record(lba: u32, size: u64, mtime: u64) -> Result<[u8; 34]> {
    let dr = make_dr(&[0u8], lba, size, true, mtime, &[])?;
    let mut out = [0u8; 34];
    out.copy_from_slice(&dr[..34]);
    Ok(out)
}

fn joliet_pad_id(s: &str, bytes: usize) -> Vec<u8> {
    let mut units: Vec<u16> = s.encode_utf16().collect();
    let cap = bytes / 2;
    units = truncate_utf16(units, cap);
    let mut out = Vec::with_capacity(bytes);
    for u in units { out.extend_from_slice(&u.to_be_bytes()); }
    out.resize(bytes, 0);
    out
}

fn build_vd(
    vd_type: u8, joliet: bool, volume_id: &str, total_sectors: u32,
    pt_size: u32, pt_l: u32, pt_m: u32, root_lba: u32, root_size: u64, mtime: u64,
) -> Result<Vec<u8>> {
    let mut v = vec![0u8; SECTOR];
    v[0] = vd_type;
    v[1..6].copy_from_slice(b"CD001");
    v[6] = 1;
    v[7] = 0;
    if joliet {
        fill_space(&mut v[8..40]);
        let vid = joliet_pad_id(volume_id, 32);
        v[40..72].copy_from_slice(&vid);
        v[88..91].copy_from_slice(b"%/E");
        // v[91..120] stays zero
        fill_space(&mut v[190..702]);
        // Use UCS-2 spaces for the text identifiers.
        for pair in v[190..702].chunks_exact_mut(2) {
            pair[0] = 0;
            pair[1] = b' ';
        }
    } else {
        fill_space(&mut v[8..40]);
        let mut vid = [b' '; 32];
        let b = volume_id.as_bytes();
        let n = b.len().min(32);
        let clean: Vec<u8> = b[..n].iter().map(|&c| if (0x20..0x7f).contains(&c) { c } else { b'_' }).collect();
        vid[..clean.len()].copy_from_slice(&clean);
        v[40..72].copy_from_slice(&vid);
        fill_space(&mut v[190..702]);
        v[702..813].fill(b' ');
    }
    write_both_u32(&mut v, 80, total_sectors);
    write_both_u16(&mut v, 120, 1); // volume set size
    write_both_u16(&mut v, 124, 1); // volume sequence number
    write_both_u16(&mut v, 128, SECTOR as u16);
    write_both_u32(&mut v, 132, pt_size);
    v[140..144].copy_from_slice(&pt_l.to_le_bytes());
    v[144..148].copy_from_slice(&0u32.to_le_bytes());
    v[148..152].copy_from_slice(&pt_m.to_be_bytes());
    v[152..156].copy_from_slice(&0u32.to_be_bytes());
    let rr = root_record(root_lba, root_size, mtime)?;
    v[156..190].copy_from_slice(&rr);
    // text fields already padded above; file identifiers (702..813) stay spaces/zeros
    v[813..830].copy_from_slice(&vol_date(mtime));
    v[830..847].copy_from_slice(&vol_date(mtime));
    v[847..864].copy_from_slice(&([b'0'; 16].iter().copied().chain(std::iter::once(0)).collect::<Vec<_>>()));
    v[864..881].copy_from_slice(&([b'0'; 16].iter().copied().chain(std::iter::once(0)).collect::<Vec<_>>()));
    v[881] = 1; // file structure version
    Ok(v)
}

fn build_path_table(flats: &[Flat<'_>], order: &[(usize, u16)], joliet: bool, big_endian: bool) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    for &(idx, parent) in order {
        let id: &[u8] = if idx == 0 { &[0u8] } else if joliet { &flats[idx].joliet_name } else { &flats[idx].pvd_name };
        if id.len() > 255 { return Err(Error::new("iso9660: path table identifier too long")); }
        let lba = if joliet { flats[idx].joliet_dir_lba } else { flats[idx].pvd_dir_lba };
        out.push(id.len() as u8);
        out.push(0);
        if big_endian {
            out.extend_from_slice(&lba.to_be_bytes());
            out.extend_from_slice(&parent.to_be_bytes());
        } else {
            out.extend_from_slice(&lba.to_le_bytes());
            out.extend_from_slice(&parent.to_le_bytes());
        }
        out.extend_from_slice(id);
        if id.len() % 2 == 1 { out.push(0); }
    }
    Ok(out)
}

fn encode_iso(root: &Node, volume_id: &str, device_sectors: u32) -> Result<(Vec<u8>, u32, u64)> {
    let mut flats: Vec<Flat<'_>> = Vec::new();
    let root_idx = flatten(root, None, Vec::new(), Vec::new(), &mut flats)?;
    if root_idx != 0 { return Err(Error::new("iso9660: internal root index error")); }
    // Directory sizes (record lengths do not depend on extents/sizes).
    for idx in 0..flats.len() {
        if !flats[idx].node.is_dir() { continue; }
        let ents = dir_entries_pvd(&flats, idx).map(|v| v).or_else(|e| Err(e))?;
        let mut lens = Vec::new();
        for (_id, _ext, _sz, _d, _mt, susp) in &ents {
            lens.push(rec_len_for(_id.len(), susp.len())?);
        }
        flats[idx].pvd_dir_size = dir_size_for_lens(&lens) as u64;
        let jents = dir_entries_joliet(&flats, idx);
        let mut jlens = Vec::new();
        for (id, _, _, _, _) in &jents {
            jlens.push(rec_len_for(id.len(), 0)?);
        }
        flats[idx].joliet_dir_size = dir_size_for_lens(&jlens) as u64;
    }
    // BFS directory numbering for path tables.
    let mut order: Vec<(usize, u16)> = vec![(0, 1)];
    let mut qi = 0usize;
    while qi < order.len() {
        let (idx, _) = order[qi];
        let mut kids: Vec<usize> = (0..flats.len()).filter(|&i| flats[i].parent == Some(idx) && flats[i].node.is_dir()).collect();
        kids.sort_by(|&a, &b| flats[a].pvd_name.cmp(&flats[b].pvd_name));
        for c in kids {
            if order.len() >= u16::MAX as usize { return Err(Error::new("iso9660: too many directories")); }
            order.push((c, (qi + 1) as u16));
        }
        qi += 1;
    }
    // Path table sizes.
    let pt_size_len = |joliet: bool| -> Result<usize> {
        let mut n = 0usize;
        for &(idx, _) in &order {
            let len = if idx == 0 { 1 } else if joliet { flats[idx].joliet_name.len() } else { flats[idx].pvd_name.len() };
            if len > 255 { return Err(Error::new("iso9660: path table identifier too long")); }
            n += 8 + len + (len % 2);
        }
        Ok(n)
    };
    let pvd_pt_len = pt_size_len(false)?;
    let joliet_pt_len = pt_size_len(true)?;
    let pt_sectors = |n: usize| -> u32 { (n.div_ceil(SECTOR)).max(1) as u32 };
    let pvd_pt_secs = pt_sectors(pvd_pt_len);
    let joliet_pt_secs = pt_sectors(joliet_pt_len);
    let mut cursor: u32 = 19;
    let pvd_pt_l = cursor; cursor += pvd_pt_secs;
    let pvd_pt_m = cursor; cursor += pvd_pt_secs;
    let joliet_pt_l = cursor; cursor += joliet_pt_secs;
    let joliet_pt_m = cursor; cursor += joliet_pt_secs;
    // PVD directories.
    let pvd_root_lba = cursor;
    for f in flats.iter_mut() {
        if f.node.is_dir() {
            f.pvd_dir_lba = cursor;
            cursor = cursor.checked_add((f.pvd_dir_size / SECTOR as u64) as u32).ok_or_else(|| Error::new("iso9660: image is too large"))?;
        }
    }
    // File / symlink data (shared by both trees).
    for f in flats.iter_mut() {
        if !f.node.is_dir() && !f.node.data.is_empty() {
            f.file_lba = cursor;
            let secs = f.node.data.len().div_ceil(SECTOR) as u32;
            cursor = cursor.checked_add(secs).ok_or_else(|| Error::new("iso9660: image is too large"))?;
        }
    }
    // Joliet directories.
    let joliet_root_lba = cursor;
    for f in flats.iter_mut() {
        if f.node.is_dir() {
            f.joliet_dir_lba = cursor;
            cursor = cursor.checked_add((f.joliet_dir_size / SECTOR as u64) as u32).ok_or_else(|| Error::new("iso9660: image is too large"))?;
        }
    }
    let needed_sectors = cursor;
    let total_sectors = needed_sectors.max(device_sectors);
    let mut buf = vec![0u8; needed_sectors as usize * SECTOR];
    // Path tables.
    let pvd_pt_l_bytes = build_path_table(&flats, &order, false, false)?;
    let pvd_pt_m_bytes = build_path_table(&flats, &order, false, true)?;
    let joliet_pt_l_bytes = build_path_table(&flats, &order, true, false)?;
    let joliet_pt_m_bytes = build_path_table(&flats, &order, true, true)?;
    let mut place = |lba: u32, bytes: &[u8]| -> Result<()> {
        let off = lba as usize * SECTOR;
        if off + bytes.len() > buf.len() { return Err(Error::new("iso9660: internal path table overflow")); }
        buf[off..off + bytes.len()].copy_from_slice(bytes);
        Ok(())
    };
    place(pvd_pt_l, &pvd_pt_l_bytes)?;
    place(pvd_pt_m, &pvd_pt_m_bytes)?;
    place(joliet_pt_l, &joliet_pt_l_bytes)?;
    place(joliet_pt_m, &joliet_pt_m_bytes)?;
    // Directory data.
    for idx in 0..flats.len() {
        if !flats[idx].node.is_dir() { continue; }
        let ents = dir_entries_pvd(&flats, idx)?;
        let mut recs = Vec::new();
        for (id, ext, sz, is_dir, mt, susp) in ents {
            recs.push(make_dr(&id, ext, sz, is_dir, mt, &susp)?);
        }
        let packed = pack_dir_records(&recs);
        if packed.len() as u64 != flats[idx].pvd_dir_size {
            return Err(Error::new("iso9660: internal PVD directory size mismatch"));
        }
        let off = flats[idx].pvd_dir_lba as usize * SECTOR;
        buf[off..off + packed.len()].copy_from_slice(&packed);

        let jents = dir_entries_joliet(&flats, idx);
        let mut jrecs = Vec::new();
        for (id, ext, sz, is_dir, mt) in jents {
            jrecs.push(make_dr(&id, ext, sz, is_dir, mt, &[])?);
        }
        let jpacked = pack_dir_records(&jrecs);
        if jpacked.len() as u64 != flats[idx].joliet_dir_size {
            return Err(Error::new("iso9660: internal Joliet directory size mismatch"));
        }
        let joff = flats[idx].joliet_dir_lba as usize * SECTOR;
        buf[joff..joff + jpacked.len()].copy_from_slice(&jpacked);
    }
    // File data.
    for f in &flats {
        if !f.node.is_dir() && !f.node.data.is_empty() {
            let off = f.file_lba as usize * SECTOR;
            buf[off..off + f.node.data.len()].copy_from_slice(&f.node.data);
        }
    }
    // Volume descriptors.
    let now = now_secs();
    let pvd = build_vd(1, false, volume_id, total_sectors, pvd_pt_len as u32, pvd_pt_l, pvd_pt_m, pvd_root_lba, flats[0].pvd_dir_size, now)?;
    let svd = build_vd(2, true, volume_id, total_sectors, joliet_pt_len as u32, joliet_pt_l, joliet_pt_m, joliet_root_lba, flats[0].joliet_dir_size, now)?;
    buf[16 * SECTOR..17 * SECTOR].copy_from_slice(&pvd);
    buf[17 * SECTOR..18 * SECTOR].copy_from_slice(&svd);
    let term_off = 18 * SECTOR;
    buf[term_off] = 255;
    buf[term_off + 1..term_off + 6].copy_from_slice(b"CD001");
    buf[term_off + 6] = 1;
    Ok((buf, pvd_root_lba, flats[0].pvd_dir_size))
}

pub(crate) fn format_iso(dev: &dyn BlockDevice, opts: &FormatOptions) -> Result<()> {
    if !dev.writable() {
        return Err(Error::new("mkfs: image is read-only; open with writable=True"));
    }
    let now = now_secs();
    let root = Node::dir("", now);
    let label = if opts.label.trim().is_empty() { "QEMUFS".to_string() } else { opts.label.clone() };
    let dev_sectors = dev.size().div_ceil(SECTOR as u64) as u32;
    let (buf, _rl, _rs) = encode_iso(&root, &label, dev_sectors)?;
    if dev.size() < buf.len() as u64 {
        return Err(Error::new(format!(
            "mkfs: image is too small for an ISO 9660 filesystem (need at least {} bytes)",
            buf.len()
        )));
    }
    dev.write_at(&buf, 0)?;
    let used = buf.len() as u64;
    if dev.size() > used {
        zero_range(dev, used, dev.size())?;
    }
    Ok(())
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sl_continuation_flag_has_no_path_text() {
        let mut e = vec![b'S', b'L', 1, 1, 0];
        // Continuation component (bit 0) carrying placeholder data.
        e.extend_from_slice(&[0x01, 3, b'a', b'b', b'c']);
        // A normal component after it.
        e.extend_from_slice(&[0x00, 6, b't', b'a', b'r', b'g', b'e', b't']);
        e[2] = e.len() as u8;
        let mut out = String::new();
        parse_sl_into(&e, &mut out);
        assert_eq!(out, "target");
    }
}
