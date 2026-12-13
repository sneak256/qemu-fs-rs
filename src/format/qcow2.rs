// SPDX-License-Identifier: MIT
// Ported from QEMU (see NOTICE); Copyright (c) 2003-2008 Fabrice Bellard and QEMU contributors.
//! QCOW2 reader — ported from QEMU `block/qcow2.c`, `block/qcow2-cluster.c`
//! and `block/qcow2-snapshot.c` (read path only).

use crate::io::*;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

const QCOW_MAGIC: u32 = 0x5146_49fb;
const L1E_OFFSET_MASK: u64 = 0x00ff_ffff_ffff_fe00;
const L2E_OFFSET_MASK: u64 = 0x00ff_ffff_ffff_fe00;
const OFLAG_COPIED: u64 = 1 << 63;
const OFLAG_COMPRESSED: u64 = 1 << 62;
const OFLAG_ZERO: u64 = 1;
const COMPRESSED_SECTOR: u64 = 512;

const INCOMPAT_NAMES: &[(&str, &str)] = &[
    ("dirty bit", "dirty"),
    ("corrupt bit", "corrupt"),
    ("external data file", "external_data_file"),
    ("compression type bit", "compression_type"),
    ("extended L2 entries", "extended_l2"),
];
const COMPAT_NAMES: &[(&str, &str)] = &[
    ("lazy refcounts", "lazy_refcounts"),
];
const AUTOCLEAR_NAMES: &[(&str, &str)] = &[
    ("bitmaps", "bitmaps"),
    ("raw external data", "raw_external_data"),
];

pub struct Snapshot {
    pub id: String,
    pub name: String,
    pub vm_state_size: u64,
    pub date_sec: u32,
}

pub struct Qcow2 {
    dev: Arc<dyn BlockDevice>,
    pub version: u32,
    pub cluster_bits: u32,
    pub cluster_size: u64,
    pub size: u64,
    pub backing_file: Option<String>,
    pub backing_missing: Option<String>,
    backing: Option<Arc<dyn BlockDevice>>,
    pub crypt_method: u32,
    pub incompatible_features: u64,
    pub compatible_features: u64,
    pub autoclear_features: u64,
    pub refcount_order: u32,
    pub header_length: u32,
    pub compression_type: u8,
    pub data_file: Option<String>,
    pub snapshots: Vec<Snapshot>,
    l1: Vec<u64>,
    l1_size: u32,
    ext_l2: bool,
    csize_shift: u32,
    csize_mask: u64,
    cluster_offset_mask: u64,
    l2_cache: Mutex<HashMap<u64, Arc<Vec<u8>>>>,
}

fn rd_be16(b: &[u8], o: usize) -> u16 {
    u16::from_be_bytes([b[o], b[o + 1]])
}

impl Qcow2 {
    pub fn open(dev: Arc<dyn BlockDevice>) -> Result<Qcow2> {
        Qcow2::open_with(dev, None, 0)
    }

    pub fn open_with(
        dev: Arc<dyn BlockDevice>,
        base_dir: Option<&std::path::Path>,
        depth: u32,
    ) -> Result<Qcow2> {
        Qcow2::open_with_opts(dev, base_dir, depth, false)
    }

    pub fn open_with_opts(
        dev: Arc<dyn BlockDevice>,
        base_dir: Option<&std::path::Path>,
        depth: u32,
        allow_backing: bool,
    ) -> Result<Qcow2> {
        let hdr = read_vec(&*dev, 0, 104)?;
        if hdr.len() < 72 {
            return Err(Error::new("qcow2: short header"));
        }
        if rd_be32(&hdr, 0) != QCOW_MAGIC {
            return Err(Error::new("qcow2: bad magic"));
        }
        let version = rd_be32(&hdr, 4);
        if !(2..=3).contains(&version) {
            return Err(Error::new(format!("qcow2: unsupported version {version}")));
        }
        let backing_file_offset = rd_be64(&hdr, 8);
        let backing_file_size = rd_be32(&hdr, 16);
        let cluster_bits = rd_be32(&hdr, 20);
        if !(9..=21).contains(&cluster_bits) {
            return Err(Error::new(format!("qcow2: bad cluster_bits {cluster_bits}")));
        }
        let size = rd_be64(&hdr, 24);
        let crypt_method = rd_be32(&hdr, 32);
        let l1_size = rd_be32(&hdr, 36);
        let l1_table_offset = rd_be64(&hdr, 40);
        let refcount_table_offset = rd_be64(&hdr, 48);
        let refcount_table_clusters = rd_be32(&hdr, 56);
        let nb_snapshots = rd_be32(&hdr, 60);
        let snapshots_offset = rd_be64(&hdr, 64);

        let (mut incompatible_features, mut compatible_features, mut autoclear_features) =
            (0u64, 0u64, 0u64);
        let mut refcount_order = 4u32;
        let mut header_length = 72u32;
        let mut compression_type = 0u8;
        if version >= 3 {
            incompatible_features = rd_be64(&hdr, 72);
            compatible_features = rd_be64(&hdr, 80);
            autoclear_features = rd_be64(&hdr, 88);
            refcount_order = rd_be32(&hdr, 96);
            header_length = rd_be32(&hdr, 100);
            let more = read_vec(&*dev, 104, 8)?;
            compression_type = more[0];
        }

        let cluster_size = 1u64 << cluster_bits;
        if l1_size as u64 > 32 * 1024 * 1024 {
            return Err(Error::new("qcow2: L1 table too large"));
        }
        let l1_raw = read_vec_or_zero(&*dev, l1_table_offset, l1_size as usize * 8)?;
        let mut l1 = Vec::with_capacity(l1_size as usize);
        for i in 0..l1_size as usize {
            l1.push(rd_be64(&l1_raw, i * 8));
        }

        let backing_file = if backing_file_offset != 0 && backing_file_size > 0 {
            let n = (backing_file_size as usize).min(1024);
            let b = read_vec(&*dev, backing_file_offset, n)?;
            let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
            Some(String::from_utf8_lossy(&b[..end]).to_string())
        } else {
            None
        };

        // header extensions (v3)
        let mut data_file = None;
        if version >= 3 && header_length as u64 >= 104 {
            let mut pos = header_length as u64;
            loop {
                let eh = match read_vec(&*dev, pos, 8) {
                    Ok(v) => v,
                    Err(_) => break,
                };
                if eh.iter().all(|&c| c == 0) {
                    break;
                }
                let etype = rd_be32(&eh, 0);
                let elen = rd_be32(&eh, 4) as u64;
                if elen == 0 || elen > 1 << 24 {
                    break;
                }
                let body = read_vec(&*dev, pos + 8, elen as usize).unwrap_or_default();
                match etype {
                    0x44415441 => {
                        // "DATA" — external data file name
                        let end = body.iter().position(|&c| c == 0).unwrap_or(body.len());
                        data_file = Some(String::from_utf8_lossy(&body[..end]).to_string());
                    }
                    _ => {}
                }
                pos += 8 + elen;
                pos = (pos + 7) & !7u64;
                if pos > 1024 * 1024 {
                    break;
                }
            }
        }

        // snapshots
        let mut snapshots = Vec::new();
        if nb_snapshots > 0 && nb_snapshots < 1_000_000 {
            let tbl = read_vec(&*dev, snapshots_offset, nb_snapshots as usize * 8)?;
            for i in 0..nb_snapshots as usize {
                let sh_off = rd_be64(&tbl, i * 8);
                let sh = match read_vec(&*dev, sh_off, 40) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                let l1_sz = rd_be32(&sh, 8);
                let id_sz = rd_be16(&sh, 12) as usize;
                let name_sz = rd_be16(&sh, 14) as usize;
                let date_sec = rd_be32(&sh, 16);
                let vm_state_size = rd_be32(&sh, 28);
                let mut extra = 0u64;
                let extra_sz = rd_be32(&sh, 32);
                if extra_sz >= 8 {
                    let e = read_vec(&*dev, sh_off + 40, 8).unwrap_or_default();
                    if e.len() == 8 {
                        extra = rd_be64(&e, 0);
                    }
                }
                let names = read_vec(&*dev, sh_off + 40 + extra_sz as u64, id_sz + name_sz)
                    .unwrap_or_default();
                let id = String::from_utf8_lossy(&names[..id_sz.min(names.len())]).to_string();
                let name = if names.len() >= id_sz + name_sz {
                    String::from_utf8_lossy(&names[id_sz..id_sz + name_sz]).to_string()
                } else {
                    String::new()
                };
                let _ = l1_sz;
                snapshots.push(Snapshot {
                    id,
                    name,
                    vm_state_size: if extra != 0 { extra } else { vm_state_size as u64 },
                    date_sec,
                });
            }
        }

        // Resolve the backing file (relative to this image's directory).
        //
        // The backing name comes from the image and is untrusted. `join`
        // alone is not enough: an absolute name replaces the directory and a
        // `../..` name walks out of it, which would turn `Image::read` into an
        // arbitrary-file-read primitive. Resolve both sides and require the
        // backing file to stay below the image directory.
        let mut backing: Option<Arc<dyn BlockDevice>> = None;
        let mut backing_missing = None;
        if let (Some(name), Some(dir)) = (&backing_file, base_dir) {
            if !allow_backing {
                backing_missing = Some(format!(
                    "{name}: backing loading disabled (pass allow_backing=true to opt in)"
                ));
            } else if name.is_empty() || name.contains('\0') {
                return Err(Error::new("qcow2: invalid backing file name"));
            } else if Path::new(name).is_absolute() {
                return Err(Error::new(format!(
                    "qcow2: backing file {:?} is absolute; refusing to open it outside the image directory",
                    name
                )));
            } else {
                let base = if dir.as_os_str().is_empty() {
                    Path::new(".")
                } else {
                    dir
                };
                match std::fs::canonicalize(base) {
                    Ok(base) => match std::fs::canonicalize(dir.join(name)) {
                        Ok(resolved) => {
                            if !resolved.starts_with(&base) {
                                return Err(Error::new(format!(
                                    "qcow2: backing file {:?} resolves outside the image directory ({}); refusing to open it",
                                    name,
                                    resolved.display()
                                )));
                            }
                            if depth >= 8 {
                                backing_missing = Some(format!("{name}: backing chain too deep"));
                            } else {
                                match std::fs::metadata(&resolved) {
                                    Ok(md) if !md.is_file() => {
                                        backing_missing =
                                            Some(format!("{name}: backing is not a regular file"));
                                    }
                                    Ok(_) => match crate::format::open_path_ext_opts(
                                        &resolved,
                                        None,
                                        depth + 1,
                                        false,
                                        true,
                                    ) {
                                        Ok(d) => backing = Some(d),
                                        Err(e) => {
                                            backing_missing = Some(format!("{name}: {e}"))
                                        }
                                    },
                                    Err(e) => {
                                        backing_missing = Some(format!(
                                            "{name}: cannot stat backing file: {e}"
                                        ));
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            backing_missing = Some(format!(
                                "{name}: cannot resolve backing file: {e}"
                            ));
                        }
                    },
                    Err(e) => {
                        backing_missing = Some(format!(
                            "{name}: cannot resolve image directory: {e}"
                        ));
                    }
                }
            }
        }

        let csize_shift = 62 - (cluster_bits - 8);
        let csize_mask = (1u64 << (cluster_bits - 8)) - 1;
        let cluster_offset_mask = (1i64 << csize_shift) as u64 - 1;

        // Encryption: we can parse but not decrypt (AES-CBC with key from
        // secret object is out of scope, mirroring "no key supplied").
        let _ = refcount_table_offset;
        let _ = refcount_table_clusters;

        Ok(Qcow2 {
            dev,
            version,
            cluster_bits,
            cluster_size,
            size,
            backing_file,
            crypt_method,
            incompatible_features,
            compatible_features,
            autoclear_features,
            refcount_order,
            header_length,
            compression_type,
            data_file,
            snapshots,
            backing_missing,
            backing,
            l1,
            l1_size,
            ext_l2: incompatible_features & (1 << 4) != 0,
            csize_shift,
            csize_mask,
            cluster_offset_mask,
            l2_cache: Mutex::new(HashMap::new()),
        })
    }

    fn l2_bits(&self) -> u32 {
        if self.ext_l2 {
            self.cluster_bits - 4
        } else {
            self.cluster_bits - 3
        }
    }

    fn l2_table(&self, l1_index: usize) -> Result<Arc<Vec<u8>>> {
        let e = self.l1[l1_index];
        let off = e & L1E_OFFSET_MASK;
        if off == 0 {
            return Err(Error::new("qcow2: L1 entry unallocated"));
        }
        if let Some(t) = self.l2_cache.lock().unwrap().get(&off) {
            return Ok(t.clone());
        }
        let t = Arc::new(read_vec(&*self.dev, off, self.cluster_size as usize)?);
        let mut c = self.l2_cache.lock().unwrap();
        if c.len() > 64 {
            c.clear();
        }
        c.insert(off, t.clone());
        Ok(t)
    }

    fn decompress(&self, l2_entry: u64, out: &mut [u8]) -> Result<()> {
        let coffset = l2_entry & self.cluster_offset_mask;
        let nb_csectors = ((l2_entry >> self.csize_shift) & self.csize_mask) + 1;
        let csize = nb_csectors * COMPRESSED_SECTOR - (coffset & (COMPRESSED_SECTOR - 1));
        let src = read_vec(&*self.dev, coffset, csize as usize)?;
        let data = match self.compression_type {
            0 => zlib_decompress(&src, self.cluster_size as usize)?,
            other => {
                return Err(Error::new(format!(
                    "qcow2: compression type {other} not supported (zlib only)"
                )))
            }
        };
        // QEMU requires the inflated size to be exactly one cluster
        if data.len() != out.len() {
            return Err(Error::new(format!(
                "qcow2: compressed cluster inflated to {} bytes, expected {}",
                data.len(),
                out.len()
            )));
        }
        out.copy_from_slice(&data);
        Ok(())
    }

    fn read_unallocated(&self, cluster_index: u64, out: &mut [u8]) -> Result<()> {
        if let Some(b) = &self.backing {
            return b.read_at(out, cluster_index * self.cluster_size);
        }
        if let Some(m) = &self.backing_missing {
            return Err(Error::new(format!(
                "qcow2: cluster {cluster_index} is in the backing file, which could not be opened ({m})"
            )));
        }
        out.fill(0);
        Ok(())
    }

    fn read_cluster(&self, cluster_index: u64, out: &mut [u8]) -> Result<()> {
        let lb = self.l2_bits();
        let l1_index = (cluster_index >> lb) as usize;
        if l1_index >= self.l1.len() {
            return self.read_unallocated(cluster_index, out);
        }
        let slot_mask = (1u64 << lb) - 1;
        let slot = (cluster_index & slot_mask) as usize;
        let table = self.l2_table(l1_index)?;
        if self.ext_l2 {
            // Extended L2: first u64 is the standard entry, second u64 is the
            // subcluster bitmap (bits 0-31 allocated, 32-63 read-as-zero).
            let off = slot * 16;
            let entry = rd_be64(&table, off);
            let bitmap = rd_be64(&table, off + 8);
            // Low 32 bits: allocation bitmap, high 32: zero bitmap.
            let alloc = bitmap & 0xffff_ffff;
            let zero = bitmap >> 32;
            let sub = 32u64;
            let sub_size = self.cluster_size / sub;
            let host = entry & L2E_OFFSET_MASK;
            for i in 0..32usize {
                let dst = &mut out[i * sub_size as usize..(i + 1) * sub_size as usize];
                if zero & (1 << i) != 0 || host == 0 || alloc & (1 << i) == 0 {
                    dst.fill(0);
                } else {
                    self.dev
                        .read_at(dst, host + i as u64 * sub_size)?;
                }
            }
            return Ok(());
        }
        let entry = rd_be64(&table, slot * 8);
        if entry & OFLAG_COMPRESSED != 0 {
            return self.decompress(entry, out);
        }
        // QCOW2_CLUSTER_ZERO_PLAIN / ZERO_ALLOC: the cluster is explicitly zero,
        // it must not fall through to the backing file
        if entry & OFLAG_ZERO != 0 {
            out.fill(0);
            return Ok(());
        }
        if (entry & L2E_OFFSET_MASK) == 0 {
            return self.read_unallocated(cluster_index, out);
        }
        self.dev.read_at(out, entry & L2E_OFFSET_MASK)
    }
}

impl BlockDevice for Qcow2 {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, buf: &mut [u8], offset: u64) -> Result<()> {
        if self.data_file.is_some() {
            return Err(Error::new(
                "qcow2: external data file is not supported",
            ));
        }
        if self.crypt_method != 0 {
            return Err(Error::new(format!(
                "qcow2: image is encrypted (crypt_method={}); reading encrypted clusters requires a key",
                self.crypt_method
            )));
        }
        if offset >= self.size {
            buf.fill(0);
            return Ok(());
        }
        let avail = (self.size - offset).min(buf.len() as u64) as usize;
        let mut done = 0usize;
        while done < avail {
            let pos = offset + done as u64;
            let ci = pos / self.cluster_size;
            let in_cluster = (pos % self.cluster_size) as usize;
            let n = (self.cluster_size as usize - in_cluster).min(avail - done);
            let mut whole = vec![0u8; self.cluster_size as usize];
            self.read_cluster(ci, &mut whole)?;
            buf[done..done + n].copy_from_slice(&whole[in_cluster..in_cluster + n]);
            done += n;
        }
        if avail < buf.len() {
            buf[avail..].fill(0);
        }
        Ok(())
    }

    fn format_name(&self) -> &'static str {
        "qcow2"
    }

    fn describe(&self) -> Vec<(String, String)> {
        let mut v = vec![
            ("version".into(), self.version.to_string()),
            ("cluster_size".into(), self.cluster_size.to_string()),
            ("virtual_size".into(), self.size.to_string()),
            ("l1_size".into(), self.l1_size.to_string()),
            ("crypt_method".into(), match self.crypt_method {
                0 => "none".into(),
                1 => "AES-CBC".into(),
                2 => "LUKS".into(),
                x => format!("{x}"),
            }),
            ("refcount_order".into(), self.refcount_order.to_string()),
            ("header_length".into(), self.header_length.to_string()),
            ("compression_type".into(), match self.compression_type {
                0 => "zlib".into(),
                1 => "zstd".into(),
                x => format!("{x}"),
            }),
            ("extended_l2".into(), self.ext_l2.to_string()),
            ("snapshots".into(), self.snapshots.len().to_string()),
            ("copied_flag".into(), (OFLAG_COPIED != 0).to_string()),
        ];
        if let Some(b) = &self.backing_file {
            v.push(("backing_file".into(), b.clone()));
        }
        if let Some(m) = &self.backing_missing {
            v.push(("backing_missing".into(), m.clone()));
        }
        if let Some(d) = &self.data_file {
            v.push(("data_file".into(), d.clone()));
        }
        v.push((
            "incompatible_features".into(),
            feature_list(self.incompatible_features, INCOMPAT_NAMES),
        ));
        v.push((
            "compatible_features".into(),
            feature_list(self.compatible_features, COMPAT_NAMES),
        ));
        v.push((
            "autoclear_features".into(),
            feature_list(self.autoclear_features, AUTOCLEAR_NAMES),
        ));
        for (i, s) in self.snapshots.iter().enumerate() {
            v.push((
                format!("snapshot[{i}]"),
                format!("{} ({}, vm_state={} bytes)", s.name, s.id, s.vm_state_size),
            ));
        }
        v
    }
}

pub fn feature_list(bits: u64, names: &[(&str, &str)]) -> String {
    if bits == 0 {
        return "none".into();
    }
    let mut out = Vec::new();
    for (i, (label, _)) in names.iter().enumerate() {
        if bits & (1 << i) != 0 {
            out.push(format!("{label} (bit {i})"));
        }
    }
    let known: u64 = if names.len() >= 64 { u64::MAX } else { (1u64 << names.len()) - 1 };
    let unknown = bits & !known;
    if unknown != 0 {
        out.push(format!("unknown 0x{unknown:x}"));
    }
    out.join(", ")
}

fn read_vec_or_zero(dev: &dyn BlockDevice, off: u64, len: usize) -> Result<Vec<u8>> {
    read_vec(dev, off, len)
}
