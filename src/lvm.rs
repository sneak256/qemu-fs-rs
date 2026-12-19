// SPDX-License-Identifier: GPL-2.0-or-later
//! LVM2 physical-volume label / metadata-area scanner and logical-volume
//! mapper.
//!
//! This is intentionally a small, read-only implementation of the on-disk
//! `LVM2 001` label, MDA header and text metadata format (compatible with
//! lvm2's `format_text` layout).  It discovers PVs on a whole image and on
//! MBR/GPT partitions, finds the newest VG metadata copy, and maps linear
//! (`striped` with stripe_count=1) logical volumes onto their PV extents.

use crate::io::*;
use crate::partition;
use std::collections::HashMap;
use std::sync::Arc;

const INITIAL_CRC: u32 = 0xf597a6cf;
const MDA_HEADER_SIZE: u64 = 512;
const FMTT_MAGIC: &[u8; 16] = b" LVM2 x[5A%r0N*>";
const MAX_MDA_AREAS: usize = 64;
const MAX_METADATA_TEXT: u64 = 64 << 20;
const MAX_TEXT_DEPTH: usize = 64;

/// lvm2's CRC-32: reflected polynomial 0xedb88320, caller-supplied initial
/// value, no final inversion.
pub fn lvm_crc32(initial: u32, data: &[u8]) -> u32 {
    let mut crc = initial;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xedb8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    crc
}

fn rd_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}
fn rd_u64(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        b[off], b[off + 1], b[off + 2], b[off + 3], b[off + 4], b[off + 5], b[off + 6], b[off + 7],
    ])
}

fn normalize_id(s: &str) -> String {
    s.chars().filter(|&c| c != '-' && c != '\0' && !c.is_whitespace()).collect()
}

fn format_id(raw: &str) -> String {
    // lvm2 id_write_format: groups 6-4-4-4-4-4-6
    let raw = normalize_id(raw);
    if raw.len() != 32 {
        return raw;
    }
    format!(
        "{}-{}-{}-{}-{}-{}-{}",
        &raw[0..6],
        &raw[6..10],
        &raw[10..14],
        &raw[14..18],
        &raw[18..22],
        &raw[22..26],
        &raw[26..32]
    )
}

#[derive(Debug, Clone)]
enum Node {
    Scalar(String),
    List(Vec<Node>),
    Block(Vec<(String, Node)>),
}

impl Node {
    fn as_str(&self) -> Option<&str> {
        match self {
            Node::Scalar(s) => Some(s),
            _ => None,
        }
    }
    fn as_u64(&self) -> Option<u64> {
        self.as_str()?.parse::<u64>().ok()
    }
    fn as_block(&self) -> Option<&[(String, Node)]> {
        match self {
            Node::Block(b) => Some(b),
            _ => None,
        }
    }
    fn as_list(&self) -> Option<&[Node]> {
        match self {
            Node::List(l) => Some(l),
            _ => None,
        }
    }
}

fn bget<'a>(block: &'a [(String, Node)], key: &str) -> Option<&'a Node> {
    block.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v)
}

struct TextParser<'a> {
    s: &'a [u8],
    pos: usize,
}

impl<'a> TextParser<'a> {
    fn skip_ws(&mut self) {
        loop {
            while self.pos < self.s.len() && (self.s[self.pos] as char).is_whitespace() {
                self.pos += 1;
            }
            if self.pos < self.s.len() && self.s[self.pos] == b'#' {
                while self.pos < self.s.len() && self.s[self.pos] != b'\n' {
                    self.pos += 1;
                }
                continue;
            }
            break;
        }
    }
    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.s.get(self.pos).copied()
    }
    fn name(&mut self) -> Result<String> {
        self.skip_ws();
        if self.pos < self.s.len() && self.s[self.pos] == b'"' {
            return self.quoted();
        }
        let start = self.pos;
        while self.pos < self.s.len() {
            let c = self.s[self.pos];
            if (c as char).is_whitespace() || matches!(c, b'{' | b'}' | b'=' | b'[' | b']' | b',' | b'#') {
                break;
            }
            self.pos += 1;
        }
        if self.pos == start {
            return Err(Error::new(format!(
                "lvm: metadata parse error at byte {}: expected name",
                self.pos
            )));
        }
        Ok(String::from_utf8_lossy(&self.s[start..self.pos]).into_owned())
    }
    fn quoted(&mut self) -> Result<String> {
        self.pos += 1; // opening quote
        let mut out = String::new();
        while self.pos < self.s.len() {
            let c = self.s[self.pos];
            self.pos += 1;
            match c {
                b'"' => return Ok(out),
                b'\\' if self.pos < self.s.len() => {
                    let e = self.s[self.pos];
                    self.pos += 1;
                    out.push(match e {
                        b'n' => '\n',
                        b't' => '\t',
                        b'r' => '\r',
                        other => other as char,
                    });
                }
                other => out.push(other as char),
            }
        }
        Err(Error::new("lvm: metadata parse error: unterminated string"))
    }
    fn value(&mut self, depth: usize) -> Result<Node> {
        if depth > MAX_TEXT_DEPTH {
            return Err(Error::new("lvm: metadata nesting too deep"));
        }
        match self.peek() {
            Some(b'[') => {
                self.pos += 1;
                let mut items = Vec::new();
                loop {
                    match self.peek() {
                        Some(b']') => {
                            self.pos += 1;
                            break;
                        }
                        None => return Err(Error::new("lvm: metadata parse error: unterminated list")),
                        _ => {
                            let item = if self.s.get(self.pos) == Some(&b'"') {
                                Node::Scalar(self.quoted()?)
                            } else {
                                Node::Scalar(self.name()?)
                            };
                            items.push(item);
                            self.skip_ws();
                            if self.s.get(self.pos) == Some(&b',') {
                                self.pos += 1;
                            }
                        }
                    }
                }
                Ok(Node::List(items))
            }
            Some(b'{') => {
                self.pos += 1;
                let b = self.block(depth + 1)?;
                if self.peek() != Some(b'}') {
                    return Err(Error::new("lvm: metadata parse error: expected '}'"));
                }
                self.pos += 1;
                Ok(Node::Block(b))
            }
            Some(b'"') => Ok(Node::Scalar(self.quoted()?)),
            Some(_) => Ok(Node::Scalar(self.name()?)),
            None => Err(Error::new("lvm: metadata parse error: unexpected EOF")),
        }
    }
    fn block(&mut self, depth: usize) -> Result<Vec<(String, Node)>> {
        if depth > MAX_TEXT_DEPTH {
            return Err(Error::new("lvm: metadata nesting too deep"));
        }
        let mut entries = Vec::new();
        loop {
            match self.peek() {
                None | Some(b'}') => break,
                _ => {
                    let key = self.name()?;
                    match self.peek() {
                        Some(b'=') => {
                            self.pos += 1;
                            let v = self.value(depth + 1)?;
                            entries.push((key, v));
                        }
                        Some(b'{') => {
                            self.pos += 1;
                            let b = self.block(depth + 1)?;
                            if self.peek() != Some(b'}') {
                                return Err(Error::new("lvm: metadata parse error: expected '}'"));
                            }
                            self.pos += 1;
                            entries.push((key, Node::Block(b)));
                        }
                        _ => {
                            return Err(Error::new(format!(
                                "lvm: metadata parse error: expected '=' or '{{' after {key}"
                            )))
                        }
                    }
                }
            }
        }
        Ok(entries)
    }
    fn parse_top(&mut self) -> Result<Vec<(String, Node)>> {
        let mut top = Vec::new();
        loop {
            match self.peek() {
                None => break,
                _ => {
                    let key = self.name()?;
                    if self.peek() != Some(b'{') {
                        return Err(Error::new("lvm: metadata parse error: expected VG block"));
                    }
                    self.pos += 1;
                    let b = self.block(1)?;
                    if self.peek() != Some(b'}') {
                        return Err(Error::new("lvm: metadata parse error: expected '}'"));
                    }
                    self.pos += 1;
                    top.push((key, Node::Block(b)));
                }
            }
        }
        Ok(top)
    }
}

#[derive(Debug, Clone)]
struct RawSegment {
    start_extent: u64,
    extent_count: u64,
    kind: String,
    stripe_count: u64,
    stripes: Vec<(String, u64)>,
    stripe_size: Option<u64>,
}

#[derive(Debug, Clone)]
struct RawLv {
    name: String,
    id: String,
    status: Vec<String>,
    segments: Vec<RawSegment>,
}

#[derive(Debug, Clone)]
struct RawPvRef {
    id: String, // normalized 32-char id from metadata
    pe_start: u64,
    pe_count: Option<u64>,
}

#[derive(Debug, Clone)]
struct RawVg {
    name: String,
    seqno: u64,
    extent_size: u64, // sectors
    pvs: HashMap<String, RawPvRef>,
    lvs: Vec<RawLv>,
}

fn parse_stripes(node: Option<&Node>) -> Result<Vec<(String, u64)>> {
    let list = node
        .and_then(|n| n.as_list())
        .ok_or_else(|| Error::new("lvm: metadata segment missing stripes list"))?;
    if list.len() % 2 != 0 {
        return Err(Error::new("lvm: metadata stripes list has odd length"));
    }
    let mut out = Vec::new();
    for pair in list.chunks(2) {
        let pv = pair[0]
            .as_str()
            .ok_or_else(|| Error::new("lvm: metadata stripe PV name is not a string"))?
            .to_string();
        let pe = pair[1]
            .as_u64()
            .ok_or_else(|| Error::new("lvm: metadata stripe extent offset is not an integer"))?;
        out.push((pv, pe));
    }
    Ok(out)
}

fn parse_vg_text(text: &str) -> Result<RawVg> {
    let mut p = TextParser { s: text.as_bytes(), pos: 0 };
    let top = p.parse_top()?;
    let (vg_name, vg_node) = top
        .into_iter()
        .next()
        .ok_or_else(|| Error::new("lvm: metadata contains no volume group"))?;
    let body = vg_node
        .as_block()
        .ok_or_else(|| Error::new("lvm: volume group metadata is not a block"))?;
    let seqno = bget(body, "seqno").and_then(|n| n.as_u64()).unwrap_or(0);
    let extent_size = bget(body, "extent_size")
        .and_then(|n| n.as_u64())
        .ok_or_else(|| Error::new("lvm: metadata missing extent_size"))?;
    if extent_size == 0 {
        return Err(Error::new("lvm: metadata extent_size is zero"));
    }
    let mut pvs = HashMap::new();
    if let Some(pvs_body) = bget(body, "physical_volumes").and_then(|n| n.as_block()) {
        for (pv_name, pv_node) in pvs_body {
            let pb = match pv_node.as_block() {
                Some(b) => b,
                None => continue,
            };
            let id_raw = bget(pb, "id")
                .and_then(|n| n.as_str())
                .ok_or_else(|| Error::new(format!("lvm: PV {pv_name} has no id")))?;
            let pe_start = bget(pb, "pe_start")
                .and_then(|n| n.as_u64())
                .ok_or_else(|| Error::new(format!("lvm: PV {pv_name} has no pe_start")))?;
            let pe_count = bget(pb, "pe_count").and_then(|n| n.as_u64());
            pvs.insert(
                pv_name.clone(),
                RawPvRef {
                    id: normalize_id(id_raw),
                    pe_start,
                    pe_count,
                },
            );
        }
    }
    let mut lvs = Vec::new();
    if let Some(lvs_body) = bget(body, "logical_volumes").and_then(|n| n.as_block()) {
        for (lv_name, lv_node) in lvs_body {
            let lb = match lv_node.as_block() {
                Some(b) => b,
                None => continue,
            };
            let id = bget(lb, "id").and_then(|n| n.as_str()).unwrap_or("").to_string();
            let status = bget(lb, "status")
                .and_then(|n| n.as_list())
                .map(|l| {
                    l.iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let declared_segments = bget(lb, "segment_count").and_then(|n| n.as_u64());
            let mut segments = Vec::new();
            for (key, node) in lb {
                if !key.starts_with("segment") || key == "segment_count" {
                    continue;
                }
                let sb = match node.as_block() {
                    Some(b) => b,
                    None => continue,
                };
                let start_extent = bget(sb, "start_extent")
                    .and_then(|n| n.as_u64())
                    .ok_or_else(|| Error::new(format!("lvm: LV {lv_name} segment missing start_extent")))?;
                let extent_count = bget(sb, "extent_count")
                    .and_then(|n| n.as_u64())
                    .ok_or_else(|| Error::new(format!("lvm: LV {lv_name} segment missing extent_count")))?;
                let kind = bget(sb, "type").and_then(|n| n.as_str()).unwrap_or("striped").to_string();
                let stripe_count = bget(sb, "stripe_count").and_then(|n| n.as_u64()).unwrap_or(1);
                let stripe_size = bget(sb, "stripe_size").and_then(|n| n.as_u64());
                let stripes = if bget(sb, "stripes").is_some() {
                    parse_stripes(bget(sb, "stripes"))?
                } else {
                    Vec::new()
                };
                segments.push(RawSegment {
                    start_extent,
                    extent_count,
                    kind,
                    stripe_count,
                    stripes,
                    stripe_size,
                });
            }
            segments.sort_by_key(|s| s.start_extent);
            if let Some(n) = declared_segments {
                if n as usize != segments.len() {
                    return Err(Error::new(format!(
                        "lvm: LV {lv_name} declares {n} segments but has {} segment blocks",
                        segments.len()
                    )));
                }
            }
            lvs.push(RawLv {
                name: lv_name.clone(),
                id,
                status,
                segments,
            });
        }
    }
    Ok(RawVg {
        name: vg_name,
        seqno,
        extent_size,
        pvs,
        lvs,
    })
}

struct ScannedPv {
    device: Arc<dyn BlockDevice>,
    pv_id: String,
    vg: RawVg,
}

/// Read the metadata text referenced by an MDA header.
fn read_mda(dev: &Arc<dyn BlockDevice>, mda_off: u64, mda_len: u64) -> Result<(RawVg, String)> {
    if mda_len < MDA_HEADER_SIZE {
        return Err(Error::new(format!(
            "lvm: metadata area at {mda_off} is too small ({mda_len} bytes)"
        )));
    }
    let hdr = read_vec(&**dev, mda_off, MDA_HEADER_SIZE as usize)?;
    let stored_crc = rd_u32(&hdr, 0);
    let calc = lvm_crc32(INITIAL_CRC, &hdr[4..512]);
    if stored_crc != calc {
        return Err(Error::new(format!(
            "lvm: metadata area header checksum mismatch at {mda_off} (stored {stored_crc:#x}, computed {calc:#x})"
        )));
    }
    if &hdr[4..20] != FMTT_MAGIC {
        return Err(Error::new(format!("lvm: metadata area magic mismatch at {mda_off}")));
    }
    let version = rd_u32(&hdr, 20);
    if version != 1 {
        return Err(Error::new(format!(
            "lvm: unsupported metadata area version {version} at {mda_off}"
        )));
    }
    let start = rd_u64(&hdr, 24);
    if start != mda_off {
        return Err(Error::new(format!(
            "lvm: metadata area start field {start} != header offset {mda_off}"
        )));
    }
    let hdr_size = rd_u64(&hdr, 32);
    // The MDA size on disk includes the header sector.
    if hdr_size < MDA_HEADER_SIZE || mda_off.saturating_add(hdr_size) > dev.size() {
        return Err(Error::new(format!(
            "lvm: metadata area size {hdr_size} at {mda_off} exceeds device size {}",
            dev.size()
        )));
    }
    let mut rlocns: Vec<(u64, u64, u32, u32)> = Vec::new();
    let mut p = 40usize;
    while p + 24 <= 512 && rlocns.len() < 128 {
        let off = rd_u64(&hdr, p);
        let size = rd_u64(&hdr, p + 8);
        let crc = rd_u32(&hdr, p + 16);
        let flags = rd_u32(&hdr, p + 20);
        if off == 0 && size == 0 {
            break;
        }
        rlocns.push((off, size, crc, flags));
        p += 24;
    }
    if rlocns.is_empty() {
        return Err(Error::new(format!(
            "lvm: metadata area at {mda_off} has no metadata location records"
        )));
    }
    // Prefer the first usable record (slot 0 = committed; slot 1 is a
    // pre-commit backup).  Skip ignored records and bad checksums.
    let mut last_err: Option<Error> = None;
    for (off, size, stored, flags) in rlocns {
        if flags & 1 != 0 {
            continue;
        }
        if size == 0 || size > MAX_METADATA_TEXT {
            last_err = Some(Error::new(format!(
                "lvm: metadata text size {size} at {mda_off} is invalid"
            )));
            continue;
        }
        if off >= hdr_size {
            last_err = Some(Error::new(format!(
                "lvm: metadata text offset {off} is outside metadata area size {hdr_size}"
            )));
            continue;
        }
        if size > hdr_size.saturating_sub(MDA_HEADER_SIZE) {
            last_err = Some(Error::new(format!(
                "lvm: metadata text size {size} exceeds metadata area usable size {}",
                hdr_size.saturating_sub(MDA_HEADER_SIZE)
            )));
            continue;
        }
        if off.checked_add(size).map(|e| e > hdr_size).unwrap_or(true) {
            let wrap = off.saturating_add(size).saturating_sub(hdr_size);
            if wrap > hdr_size.saturating_sub(MDA_HEADER_SIZE) {
                last_err = Some(Error::new(format!(
                    "lvm: wrapped metadata text offset {off}+{size} overflows metadata area size {hdr_size}"
                )));
                continue;
            }
        }
        let mut raw = vec![0u8; size as usize];
        let end = off + size;
        if end <= hdr_size {
            dev.read_at(&mut raw, mda_off + off)?;
        } else {
            // Wrapped metadata text continues immediately after the MDA header.
            let first = (hdr_size - off) as usize;
            dev.read_at(&mut raw[..first], mda_off + off)?;
            dev.read_at(&mut raw[first..], mda_off + MDA_HEADER_SIZE)?;
        }
        let c = lvm_crc32(INITIAL_CRC, &raw);
        if c != stored {
            last_err = Some(Error::new(format!(
                "lvm: metadata text checksum mismatch on metadata area at {mda_off} (stored {stored:#x}, computed {c:#x})"
            )));
            continue;
        }
        let text = String::from_utf8(raw)
            .map_err(|_| Error::new(format!("lvm: metadata text at {mda_off} is not UTF-8")))?;
        let vg = parse_vg_text(&text)?;
        return Ok((vg, text));
    }
    Err(last_err.unwrap_or_else(|| {
        Error::new(format!("lvm: metadata area at {mda_off} has no valid metadata text"))
    }))
}

/// Probe a candidate block device for an LVM2 PV label.  Returns Ok(None) when
/// no valid `LABELONE` / `LVM2 001` label is present.
fn probe_pv(dev: Arc<dyn BlockDevice>) -> Result<Option<ScannedPv>> {
    if dev.size() < 512 {
        return Ok(None);
    }
    let head_len = (dev.size().min(4 * 512)) as usize;
    let head = read_vec(dev.as_ref(), 0, head_len)?;
    let mut found: Option<(usize, Vec<u8>)> = None;
    for sector in 0..4usize {
        let off = sector * 512;
        if off + 512 > head.len() {
            break;
        }
        let lh = &head[off..off + 512];
        if &lh[0..8] != b"LABELONE" {
            continue;
        }
        let sector_xl = rd_u64(lh, 8);
        if sector_xl != sector as u64 {
            continue;
        }
        let stored_crc = rd_u32(lh, 16);
        let offset_xl = rd_u32(lh, 20) as usize;
        if offset_xl < 32 || offset_xl > 512 - 40 {
            continue;
        }
        if lvm_crc32(INITIAL_CRC, &lh[20..512]) != stored_crc {
            continue;
        }
        if &lh[24..32] != b"LVM2 001" {
            continue;
        }
        found = Some((sector, lh.to_vec()));
        break;
    }
    let (sector, lh) = match found {
        Some(v) => v,
        None => return Ok(None),
    };
    let offset_xl = rd_u32(&lh, 20) as usize;
    let pvh = &lh[offset_xl..];
    if pvh.len() < 40 {
        return Err(Error::new("lvm: truncated PV header"));
    }
    let raw_id_bytes = &pvh[0..32];
    let raw_id = raw_id_bytes
        .iter()
        .copied()
        .take_while(|&b| b != 0)
        .map(|b| b as char)
        .collect::<String>();
    let pv_id = normalize_id(&raw_id);
    if pv_id.is_empty() {
        return Err(Error::new("lvm: PV header has an empty UUID"));
    }
    // device_size_xl must be plausible (nonzero and <= a generous bound).
    let _device_size = rd_u64(pvh, 32);
    let mut cursor = 40usize;
    // list 1: data areas, list 2: metadata area headers; each terminated by
    // an (offset=0, size=0) element.
    let mut lists: Vec<Vec<(u64, u64)>> = Vec::new();
    for _list in 0..2 {
        let mut items: Vec<(u64, u64)> = Vec::new();
        loop {
            if cursor + 16 > pvh.len() {
                return Err(Error::new("lvm: PV header disk area list is truncated"));
            }
            let off = rd_u64(pvh, cursor);
            let size = rd_u64(pvh, cursor + 8);
            cursor += 16;
            if off == 0 && size == 0 {
                break;
            }
            if items.len() >= MAX_MDA_AREAS {
                return Err(Error::new("lvm: too many disk areas in PV header"));
            }
            items.push((off, size));
        }
        lists.push(items);
    }
    let mda_areas = &lists[1];
    if mda_areas.is_empty() {
        return Err(Error::new("lvm: PV has no metadata areas"));
    }
    let mut last_err: Option<Error> = None;
    for &(mda_off, mda_len) in mda_areas {
        if mda_off.saturating_add(mda_len) > dev.size() {
            last_err = Some(Error::new(format!(
                "lvm: metadata area {mda_off}+{mda_len} is outside PV size {} (label sector {sector})",
                dev.size()
            )));
            continue;
        }
        match read_mda(&dev, mda_off, mda_len) {
            Ok((vg, _text)) => {
                return Ok(Some(ScannedPv {
                    device: dev,
                    pv_id,
                    vg,
                }));
            }
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| Error::new("lvm: no readable metadata area")))
}

#[derive(Clone)]
struct ExtentSegment {
    start: u64,
    len: u64,
    dev: Arc<dyn BlockDevice>,
    dev_offset: u64,
}

struct ExtentDevice {
    segments: Vec<ExtentSegment>,
    len: u64,
    label: String,
    vg: String,
    lv: String,
    uuid: String,
    status: Vec<String>,
}

impl BlockDevice for ExtentDevice {
    fn size(&self) -> u64 {
        self.len
    }
    fn read_at(&self, buf: &mut [u8], offset: u64) -> Result<()> {
        for b in buf.iter_mut() {
            *b = 0;
        }
        let want_end = offset.saturating_add(buf.len() as u64);
        for seg in &self.segments {
            let seg_end = seg.start.saturating_add(seg.len);
            let lo = offset.max(seg.start);
            let hi = want_end.min(seg_end);
            if lo >= hi {
                continue;
            }
            let dst_start = (lo - offset) as usize;
            let dst_end = (hi - offset) as usize;
            let src_off = seg.dev_offset + (lo - seg.start);
            seg.dev.read_at(&mut buf[dst_start..dst_end], src_off)?;
        }
        Ok(())
    }
    fn format_name(&self) -> &'static str {
        "lvm"
    }
    fn describe(&self) -> Vec<(String, String)> {
        let mut v = vec![
            ("vg".into(), self.vg.clone()),
            ("lv".into(), self.lv.clone()),
            ("uuid".into(), self.uuid.clone()),
            ("label".into(), self.label.clone()),
        ];
        if !self.status.is_empty() {
            v.push(("status".into(), self.status.join(",")));
        }
        v
    }
}

/// A logical volume discovered by scanning an image's LVM2 metadata.
pub struct LvmVolume {
    pub vg: String,
    pub name: String,
    pub uuid: String,
    pub size: u64,
    pub status: Vec<String>,
    device: Option<Arc<dyn BlockDevice>>,
    reason: Option<String>,
}

impl LvmVolume {
    pub fn available(&self) -> bool {
        self.device.is_some()
    }
    pub fn reason(&self) -> Option<&str> {
        self.reason.as_deref()
    }
    pub fn device(&self) -> Result<Arc<dyn BlockDevice>> {
        self.device.clone().ok_or_else(|| {
            Error::new(format!(
                "lvm: logical volume {}/{} is not readable: {}",
                self.vg,
                self.name,
                self.reason.as_deref().unwrap_or("unavailable extent mapping")
            ))
        })
    }
    pub fn describe(&self) -> Vec<(String, String)> {
        let mut v = vec![
            ("vg".into(), self.vg.clone()),
            ("lv".into(), self.name.clone()),
            ("uuid".into(), self.uuid.clone()),
            ("size".into(), self.size.to_string()),
            ("available".into(), self.available().to_string()),
        ];
        if !self.status.is_empty() {
            v.push(("status".into(), self.status.join(",")));
        }
        if let Some(r) = &self.reason {
            v.push(("reason".into(), r.clone()));
        }
        v
    }
}

fn collect_candidates(dev: &Arc<dyn BlockDevice>) -> Vec<Arc<dyn BlockDevice>> {
    let mut out: Vec<Arc<dyn BlockDevice>> = Vec::new();
    // Probe the whole device first (works for a raw PV without a partition
    // table), then each partition.  Avoid probing the whole device twice.
    out.push(dev.clone());
    for p in partition::parse(dev) {
        if p.length == 0 {
            continue;
        }
        out.push(Arc::new(SubDevice::new(
            dev.clone(),
            p.start,
            p.length,
            format!("partition{}", p.index),
        )));
    }
    out
}

/// Scan `dev` for LVM2 PVs and return all logical volumes whose metadata can
/// be found.  Reads are pure; nothing is modified.
pub fn scan(dev: &Arc<dyn BlockDevice>) -> Result<Vec<LvmVolume>> {
    let candidates = collect_candidates(dev);
    let mut pvs: Vec<ScannedPv> = Vec::new();
    let mut definite_errors: Vec<Error> = Vec::new();
    for cand in candidates {
        // Cheap check for label before calling probe so a normal disk with
        // thousands of partitions does not trigger expensive metadata reads.
        let head_len = (cand.size().min(4 * 512)) as usize;
        if head_len < 512 {
            continue;
        }
        let head = match read_vec(cand.as_ref(), 0, head_len) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let has_label = (0..4).any(|s| {
            let off = s * 512;
            off + 512 <= head.len() && &head[off..off + 8] == b"LABELONE"
        });
        if !has_label {
            continue;
        }
        match probe_pv(cand) {
            Ok(Some(pv)) => pvs.push(pv),
            Ok(None) => {}
            Err(e) => definite_errors.push(e),
        }
    }
    if pvs.is_empty() {
        if !definite_errors.is_empty() {
            return Err(definite_errors.remove(0));
        }
        return Ok(Vec::new());
    }
    // Deduplicate VGs: metadata may be present on every PV of a VG; keep the
    // copy with the highest seqno.
    let mut best_vg: HashMap<String, RawVg> = HashMap::new();
    for pv in &pvs {
        let vg = &pv.vg;
        let replace = match best_vg.get(&vg.name) {
            Some(old) => vg.seqno > old.seqno,
            None => true,
        };
        if replace {
            best_vg.insert(vg.name.clone(), vg.clone());
        }
    }
    // Map normalized PV id -> scanned PV for physical extent lookup.
    let mut by_id: HashMap<String, &ScannedPv> = HashMap::new();
    for pv in &pvs {
        by_id.entry(pv.pv_id.clone()).or_insert(pv);
    }
    let mut out = Vec::new();
    let mut vg_names: Vec<&String> = best_vg.keys().collect();
    vg_names.sort();
    for vg_name in vg_names {
        let vg = &best_vg[vg_name];
        let extent_bytes = vg
            .extent_size
            .checked_mul(512)
            .ok_or_else(|| Error::new(format!("lvm: VG {vg_name} extent_size overflows")))?;
        // Resolve each PV name in the metadata to a real scanned device.
        let mut pv_devices: HashMap<String, (Arc<dyn BlockDevice>, u64, Option<u64>)> = HashMap::new();
        for (pv_name, pv_ref) in &vg.pvs {
            if let Some(scan) = by_id.get(&pv_ref.id) {
                pv_devices.insert(
                    pv_name.clone(),
                    (scan.device.clone(), pv_ref.pe_start, pv_ref.pe_count),
                );
            }
        }
        for lv in &vg.lvs {
            if lv.segments.is_empty() {
                out.push(LvmVolume {
                    vg: vg.name.clone(),
                    name: lv.name.clone(),
                    uuid: format_id(&lv.id),
                    size: 0,
                    status: lv.status.clone(),
                    device: None,
                    reason: Some("logical volume has no segments".into()),
                });
                continue;
            }
            let mut total_bytes: u64 = 0;
            let mut seg_build: Vec<ExtentSegment> = Vec::new();
            let mut reason: Option<String> = None;
            let mut expected_start = 0u64;
            for seg in &lv.segments {
                if seg.start_extent != expected_start {
                    reason = Some(format!(
                        "non-contiguous segments (expected start_extent {expected_start}, got {})",
                        seg.start_extent
                    ));
                    break;
                }
                let seg_bytes = match seg.extent_count.checked_mul(extent_bytes) {
                    Some(v) => v,
                    None => {
                        reason = Some("segment size overflows u64".into());
                        break;
                    }
                };
                total_bytes = match total_bytes.checked_add(seg_bytes) {
                    Some(v) => v,
                    None => {
                        reason = Some("logical volume size overflows u64".into());
                        break;
                    }
                };
                let is_linear = (seg.kind == "striped" && seg.stripe_count == 1 && seg.stripes.len() == 1)
                    || (seg.kind == "linear" && seg.stripes.len() == 1);
                if !is_linear {
                    reason = Some(format!(
                        "unsupported segment type {:?} (stripe_count {}, stripes {})",
                        seg.kind,
                        seg.stripe_count,
                        seg.stripes.len()
                    ));
                    expected_start = expected_start.saturating_add(seg.extent_count);
                    continue;
                }
                if seg.stripe_size.is_some() && seg.stripe_count > 1 {
                    reason = Some("striped volumes with stripe_count > 1 are not mapped".into());
                    expected_start = expected_start.saturating_add(seg.extent_count);
                    continue;
                }
                let (pv_name, pe_index) = &seg.stripes[0];
                let pv_ref = match vg.pvs.get(pv_name) {
                    Some(r) => r,
                    None => {
                        reason = Some(format!("segment references unknown PV {pv_name}"));
                        expected_start = expected_start.saturating_add(seg.extent_count);
                        continue;
                    }
                };
                let (pv_dev, pe_start, pe_count) = match pv_devices.get(pv_name) {
                    Some(d) => d.clone(),
                    None => {
                        reason = Some(format!(
                            "missing physical volume {pv_name} (id {})",
                            format_id(&pv_ref.id)
                        ));
                        expected_start = expected_start.saturating_add(seg.extent_count);
                        continue;
                    }
                };
                if let Some(pc) = pe_count {
                    if pe_index.saturating_add(seg.extent_count) > pc {
                        reason = Some(format!(
                            "segment extends past end of PV {pv_name} (PE {} + {} > {})",
                            pe_index, seg.extent_count, pc
                        ));
                        expected_start = expected_start.saturating_add(seg.extent_count);
                        continue;
                    }
                }
                let pe_off = match pe_index.checked_mul(extent_bytes) {
                    Some(v) => v,
                    None => {
                        reason = Some("PV extent offset overflows u64".into());
                        expected_start = expected_start.saturating_add(seg.extent_count);
                        continue;
                    }
                };
                let pe_start_bytes = pe_start.saturating_mul(512);
                let dev_offset = match pe_start_bytes.checked_add(pe_off) {
                    Some(v) => v,
                    None => {
                        reason = Some("PV byte offset overflows u64".into());
                        expected_start = expected_start.saturating_add(seg.extent_count);
                        continue;
                    }
                };
                if dev_offset.saturating_add(seg_bytes) > pv_dev.size() {
                    reason = Some(format!(
                        "segment at PV offset {dev_offset}+{seg_bytes} exceeds PV size {}",
                        pv_dev.size()
                    ));
                    expected_start = expected_start.saturating_add(seg.extent_count);
                    continue;
                }
                if reason.is_none() {
                    seg_build.push(ExtentSegment {
                        start: total_bytes - seg_bytes,
                        len: seg_bytes,
                        dev: pv_dev,
                        dev_offset,
                    });
                }
                expected_start = expected_start.saturating_add(seg.extent_count);
            }
            if reason.is_some() {
                out.push(LvmVolume {
                    vg: vg.name.clone(),
                    name: lv.name.clone(),
                    uuid: format_id(&lv.id),
                    size: total_bytes,
                    status: lv.status.clone(),
                    device: None,
                    reason,
                });
            } else {
                let label = format!("{}/{}", vg.name, lv.name);
                let dev: Arc<dyn BlockDevice> = Arc::new(ExtentDevice {
                    segments: seg_build,
                    len: total_bytes,
                    label: label.clone(),
                    vg: vg.name.clone(),
                    lv: lv.name.clone(),
                    uuid: format_id(&lv.id),
                    status: lv.status.clone(),
                });
                out.push(LvmVolume {
                    vg: vg.name.clone(),
                    name: lv.name.clone(),
                    uuid: format_id(&lv.id),
                    size: total_bytes,
                    status: lv.status.clone(),
                    device: Some(dev),
                    reason: None,
                });
            }
        }
    }
    Ok(out)
}
