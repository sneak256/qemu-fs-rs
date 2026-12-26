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
    pub l1_table_offset: u64,
    pub l1_size: u32,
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
    pub writable: bool,
    l1: Mutex<Vec<u64>>,
    l1_size: u32,
    l1_table_offset: u64,
    ext_l2: bool,
    csize_shift: u32,
    csize_mask: u64,
    cluster_offset_mask: u64,
    l2_cache: Mutex<HashMap<u64, Arc<Vec<u8>>>>,
    refcount_table_offset: u64,
    refcount_table_clusters: u32,
    rc_width: u64,
    rc_entries: u64,
    rc_cache: Mutex<HashMap<u64, Vec<u8>>>,
    alloc_hint: Mutex<u64>,
    /// Clusters picked by `alloc_cluster_noref()` whose refcount has not been
    /// written yet (the refcount block covering them may itself still be
    /// under allocation, which would otherwise pick the same cluster again).
    reserved: Mutex<Vec<u64>>,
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

        // snapshots: QEMU stores the table entries inline (header, extra
        // data, id string, name), 8-byte aligned; `snapshots_offset` is not a
        // pointer table. Field offsets follow QCowSnapshotHeader exactly:
        // l1_table_offset@0, l1_size@8, id_str_size@12, name_size@14,
        // date_sec@16, date_nsec@20, vm_clock_nsec@24, vm_state_size@32,
        // extra_data_size@36, then extra data, id and name.
        let mut snapshots = Vec::new();
        if nb_snapshots > 0 && nb_snapshots < 1_000_000 {
            let mut pos = snapshots_offset;
            for _ in 0..nb_snapshots {
                pos = (pos + 7) & !7u64;
                let sh = match read_vec(&*dev, pos, 40) {
                    Ok(v) => v,
                    Err(_) => break,
                };
                let l1_off = rd_be64(&sh, 0);
                let l1_sz = rd_be32(&sh, 8);
                let id_sz = rd_be16(&sh, 12) as u64;
                let name_sz = rd_be16(&sh, 14) as u64;
                let date_sec = rd_be32(&sh, 16);
                let vm_state_32 = rd_be32(&sh, 32);
                let extra_sz = rd_be32(&sh, 36) as u64;
                let mut vm_state = vm_state_32 as u64;
                // QEMU takes vm_state_size_large once extra data covers it
                // (endof(QCowSnapshotExtraData, vm_state_size_large) == 8),
                // not once the whole 24-byte struct is present.
                if extra_sz >= 8 {
                    if let Ok(e) = read_vec(&*dev, pos + 40, 8) {
                        if e.len() == 8 {
                            vm_state = rd_be64(&e, 0);
                        }
                    }
                }
                let id_off = pos + 40 + extra_sz;
                let name_off = id_off + id_sz;
                let id = read_vec(&*dev, id_off, id_sz as usize)
                    .map(|b| String::from_utf8_lossy(&b).to_string())
                    .unwrap_or_default();
                let name = read_vec(&*dev, name_off, name_sz as usize)
                    .map(|b| String::from_utf8_lossy(&b).to_string())
                    .unwrap_or_default();
                snapshots.push(Snapshot {
                    id,
                    name,
                    vm_state_size: vm_state,
                    date_sec,
                    l1_table_offset: l1_off,
                    l1_size: l1_sz,
                });
                pos = name_off + name_sz;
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
        let rc_width = if (3..=6).contains(&refcount_order) {
            (1u64 << refcount_order) / 8
        } else {
            0
        };
        let rc_entries = if rc_width == 0 { 0 } else { cluster_size / rc_width };
        let device_writable = dev.writable();
        if device_writable {
            if crypt_method != 0 {
                return Err(Error::new(
                    "qcow2: cannot open an encrypted image for writing",
                ));
            }
            if data_file.is_some() {
                return Err(Error::new(
                    "qcow2: writing images with an external data file is not supported",
                ));
            }
            if incompatible_features & (1 << 4) != 0 {
                return Err(Error::new(
                    "qcow2: writing extended L2 images is not supported",
                ));
            }
            if rc_width == 0 {
                return Err(Error::new(format!(
                    "qcow2: refcount_order {refcount_order} is not supported for writing"
                )));
            }
            if backing_file.is_some() && backing.is_none() {
                return Err(Error::new(
                    "qcow2: writable opens need the backing file content; pass allow_backing=true",
                ));
            }
        }

        // Never let allocation hand out clusters that hold qcow2 metadata,
        // even if a synthetic image's refcount table under-reports them
        // (tests/images/disk.qcow2 has deliberately minimal refcounts).
        let mut meta_clusters: Vec<u64> = Vec::new();
        let mut mark_range = |off: u64, len: u64| {
            if off == 0 || len == 0 || cluster_size == 0 {
                return;
            }
            let first = off / cluster_size;
            let last = (off.saturating_add(len - 1)) / cluster_size;
            if last - first > 1_000_000 {
                return;
            }
            for c in first..=last {
                if !meta_clusters.contains(&c) {
                    meta_clusters.push(c);
                }
            }
        };
        mark_range(0, header_length.max(1) as u64);
        mark_range(l1_table_offset, l1_size as u64 * 8);
        mark_range(
            refcount_table_offset,
            refcount_table_clusters as u64 * cluster_size,
        );
        if refcount_table_clusters > 0
            && (refcount_table_clusters as u64).saturating_mul(cluster_size) <= 64 << 20
        {
            if let Ok(rt) = read_vec(
                &*dev,
                refcount_table_offset,
                (refcount_table_clusters as usize) * (cluster_size as usize),
            ) {
                for ent in rt.chunks_exact(8) {
                    let blk = rd_be64(ent, 0) & L1E_OFFSET_MASK;
                    if blk != 0 {
                        mark_range(blk, cluster_size);
                    }
                }
            }
        }
        for e in &l1 {
            if e & L1E_OFFSET_MASK != 0 {
                mark_range(e & L1E_OFFSET_MASK, cluster_size);
            }
        }
        for snap in &snapshots {
            mark_range(snap.l1_table_offset, snap.l1_size as u64 * 8);
            if snap.l1_size > 0 && snap.l1_size < 32 * 1024 * 1024 {
                if let Ok(sl1) = read_vec(&*dev, snap.l1_table_offset, snap.l1_size as usize * 8) {
                    for i in 0..snap.l1_size as usize {
                        let e = rd_be64(&sl1, i * 8);
                        if e & L1E_OFFSET_MASK != 0 {
                            mark_range(e & L1E_OFFSET_MASK, cluster_size);
                        }
                    }
                }
            }
        }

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
            writable: device_writable,
            l1: Mutex::new(l1),
            l1_size,
            l1_table_offset,
            ext_l2: incompatible_features & (1 << 4) != 0,
            csize_shift,
            csize_mask,
            cluster_offset_mask,
            l2_cache: Mutex::new(HashMap::new()),
            refcount_table_offset,
            refcount_table_clusters,
            rc_width,
            rc_entries,
            rc_cache: Mutex::new(HashMap::new()),
            alloc_hint: Mutex::new(0),
            reserved: Mutex::new(meta_clusters),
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
        let e = self.l1.lock().unwrap()[l1_index];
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
        if l1_index >= self.l1.lock().unwrap().len() {
            return self.read_unallocated(cluster_index, out);
        }
        if self.l1_get(l1_index) & L1E_OFFSET_MASK == 0 {
            // A sparse L1 entry is legal: the range reads as zero/backing.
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

    // ---- write path -------------------------------------------------------

    fn l1_get(&self, i: usize) -> u64 {
        self.l1.lock().unwrap()[i]
    }

    fn write_be64_at(&self, off: u64, v: u64) -> Result<()> {
        self.dev.write_at(&v.to_be_bytes(), off)
    }

    fn rc_block(&self, idx: u64) -> Result<u64> {
        let entries = self.refcount_table_entries();
        if idx >= entries {
            return Err(Error::new(
                "qcow2: refcount table is too small for the image",
            ));
        }
        let raw = read_vec(&*self.dev, self.refcount_table_offset + idx * 8, 8)?;
        Ok(rd_be64(&raw, 0) & L1E_OFFSET_MASK)
    }

    fn refcount_table_entries(&self) -> u64 {
        self.refcount_table_clusters as u64 * self.cluster_size / 8
    }

    /// Clusters addressable through the current refcount table.
    fn max_refcounted_clusters(&self) -> u64 {
        if self.rc_entries == 0 {
            0
        } else {
            self.refcount_table_entries() * self.rc_entries
        }
    }

    fn rc_load(&self, off: u64) -> Result<Vec<u8>> {
        if let Some(b) = self.rc_cache.lock().unwrap().get(&off) {
            return Ok(b.clone());
        }
        let b = read_vec(&*self.dev, off, self.cluster_size as usize)?;
        let mut c = self.rc_cache.lock().unwrap();
        if c.len() > 64 {
            c.clear();
        }
        c.insert(off, b.clone());
        Ok(b)
    }

    fn rc_store(&self, off: u64, blk: &[u8]) -> Result<()> {
        self.write_cluster_at(off, blk)?;
        let mut c = self.rc_cache.lock().unwrap();
        if c.len() > 64 {
            c.clear();
        }
        c.insert(off, blk.to_vec());
        Ok(())
    }

    fn refcount(&self, cluster: u64) -> Result<u64> {
        let idx = cluster / self.rc_entries;
        let off = self.rc_block(idx)?;
        if off == 0 {
            return Ok(0);
        }
        let blk = self.rc_load(off)?;
        Ok(rc_get(
            &blk,
            (cluster % self.rc_entries) as usize,
            self.rc_width,
        ))
    }

    /// Pick a free host cluster and mark it reserved, without writing its
    /// refcount yet. Reserving first keeps recursive refcount-block
    /// allocation from selecting the same cluster again.
    fn alloc_cluster_noref(&self) -> Result<u64> {
        let cs = self.cluster_size;
        let max = self.max_refcounted_clusters();
        if max == 0 {
            return Err(Error::new("qcow2: image has no refcount table"));
        }
        let hint = *self.alloc_hint.lock().unwrap();
        let reserved = self.reserved.lock().unwrap().clone();
        let mut found = None;
        for ci in hint..max {
            if reserved.contains(&ci) {
                continue;
            }
            if self.refcount(ci)? == 0 {
                found = Some(ci);
                break;
            }
        }
        if found.is_none() {
            for ci in 0..hint.min(max) {
                if reserved.contains(&ci) {
                    continue;
                }
                if self.refcount(ci)? == 0 {
                    found = Some(ci);
                    break;
                }
            }
        }
        let ci = match found {
            Some(ci) => ci,
            None => {
                return Err(Error::new(
                    "qcow2: no free host clusters inside the refcount table range",
                ))
            }
        };
        self.dev.ensure_len((ci + 1) * cs)?;
        *self.alloc_hint.lock().unwrap() = ci + 1;
        self.reserved.lock().unwrap().push(ci);
        Ok(ci)
    }

    fn set_refcount(&self, cluster: u64, val: u64, depth: u32) -> Result<()> {
        if depth > 8 {
            return Err(Error::new("qcow2: refcount allocation recursed too deep"));
        }
        let idx = cluster / self.rc_entries;
        let mut off = self.rc_block(idx)?;
        if off == 0 {
            if val == 0 {
                return Ok(());
            }
            let nb = self.alloc_cluster_noref()?;
            let mut blk = vec![0u8; self.cluster_size as usize];
            let inside = nb / self.rc_entries == idx;
            if inside {
                rc_put(&mut blk, (nb % self.rc_entries) as usize, self.rc_width, 1);
            }
            self.rc_store(nb * self.cluster_size, &blk)?;
            self.write_be64_at(self.refcount_table_offset + idx * 8, nb * self.cluster_size)?;
            let res = if inside {
                Ok(())
            } else {
                self.set_refcount(nb, 1, depth + 1)
            };
            self.reserved.lock().unwrap().retain(|&c| c != nb);
            res?;
            off = nb * self.cluster_size;
        }
        let mut blk = self.rc_load(off)?;
        rc_put(
            &mut blk,
            (cluster % self.rc_entries) as usize,
            self.rc_width,
            val,
        );
        self.rc_store(off, &blk)
    }

    fn alloc_cluster(&self, depth: u32) -> Result<u64> {
        if depth > 8 {
            return Err(Error::new("qcow2: cluster allocation recursed too deep"));
        }
        let ci = self.alloc_cluster_noref()?;
        let res = self.set_refcount(ci, 1, depth + 1);
        self.reserved.lock().unwrap().retain(|&c| c != ci);
        res?;
        Ok(ci)
    }

    fn write_cluster_at(&self, off: u64, data: &[u8]) -> Result<()> {
        debug_assert_eq!(data.len() as u64, self.cluster_size);
        self.dev.ensure_len(off + self.cluster_size)?;
        self.dev.write_at(data, off)
    }

    fn l2_entry_of(&self, ci: u64) -> Result<Option<u64>> {
        let lb = self.l2_bits();
        let li = (ci >> lb) as usize;
        if li >= self.l1.lock().unwrap().len() {
            return Ok(None);
        }
        if self.l1_get(li) & L1E_OFFSET_MASK == 0 {
            return Ok(None);
        }
        let table = self.l2_table(li)?;
        let slot = (ci & ((1u64 << lb) - 1)) as usize;
        Ok(Some(rd_be64(&table, slot * 8)))
    }

    fn ensure_l2(&self, li: usize) -> Result<u64> {
        if li >= self.l1.lock().unwrap().len() {
            return Err(Error::new(
                "qcow2: write targets an L1 entry outside the table",
            ));
        }
        let cur = self.l1_get(li);
        let cur_off = cur & L1E_OFFSET_MASK;
        if cur_off != 0 {
            if cur & OFLAG_COPIED != 0 {
                return Ok(cur_off);
            }
            // The L1 entry has no COPIED flag: the L2 table is shared, most
            // likely with a snapshot. Modify a private copy instead of
            // rewriting the shared table, then release the old reference.
            let table = (*self.l2_table(li)?).clone();
            let cluster = self.alloc_cluster(0)?;
            let off = cluster * self.cluster_size;
            self.write_cluster_at(off, &table)?;
            let entry = off | OFLAG_COPIED;
            self.write_be64_at(self.l1_table_offset + li as u64 * 8, entry)?;
            self.l1.lock().unwrap()[li] = entry;
            self.l2_cache.lock().unwrap().insert(off, Arc::new(table));
            let old = cur_off / self.cluster_size;
            let rc = self.refcount(old)?;
            if rc > 0 {
                self.set_refcount(old, rc - 1, 0)?;
            }
            return Ok(off);
        }
        let cluster = self.alloc_cluster(0)?;
        let off = cluster * self.cluster_size;
        self.write_cluster_at(off, &vec![0u8; self.cluster_size as usize])?;
        let entry = off | OFLAG_COPIED;
        self.write_be64_at(self.l1_table_offset + li as u64 * 8, entry)?;
        self.l1.lock().unwrap()[li] = entry;
        Ok(off)
    }

    fn set_l2_entry(&self, ci: u64, entry: u64) -> Result<()> {
        let lb = self.l2_bits();
        let li = (ci >> lb) as usize;
        let slot = (ci & ((1u64 << lb) - 1)) as usize;
        let off = self.ensure_l2(li)?;
        let mut table = (*self.l2_table(li)?).clone();
        table[slot * 8..slot * 8 + 8].copy_from_slice(&entry.to_be_bytes());
        self.write_cluster_at(off, &table)?;
        self.l2_cache.lock().unwrap().insert(off, Arc::new(table));
        Ok(())
    }

    fn write_cluster_bytes(&self, ci: u64, in_cluster: usize, data: &[u8]) -> Result<()> {
        let cs = self.cluster_size as usize;
        let entry = self.l2_entry_of(ci)?;
        // Writing a whole cluster of zeros is common (tail scrubbing, sparse
        // truncation). Store it as a QCOW2 zero cluster instead of allocating
        // host space or rewriting compressed data.
        if in_cluster == 0 && data.len() == cs && data.iter().all(|&b| b == 0) {
            if let Some(e) = entry {
                if e & OFLAG_ZERO == 0 && e & OFLAG_COMPRESSED == 0 {
                    let host = e & L2E_OFFSET_MASK;
                    if host != 0 {
                        let hc = host / self.cluster_size;
                        let rc = self.refcount(hc)?;
                        if rc > 0 {
                            self.set_refcount(hc, rc - 1, 0)?;
                        }
                    }
                } else if e & OFLAG_COMPRESSED != 0 {
                    let coffset = e & self.cluster_offset_mask;
                    let nb_csectors = ((e >> self.csize_shift) & self.csize_mask) + 1;
                    let csize = nb_csectors * COMPRESSED_SECTOR
                        - (coffset & (COMPRESSED_SECTOR - 1));
                    let first = coffset / self.cluster_size;
                    let last = (coffset + csize - 1) / self.cluster_size;
                    for hc in first..=last {
                        if self.reserved.lock().unwrap().contains(&hc) {
                            continue;
                        }
                        let rc = self.refcount(hc)?;
                        if rc > 0 {
                            self.set_refcount(hc, rc - 1, 0)?;
                        }
                    }
                }
            }
            if entry != Some(OFLAG_ZERO) {
                self.set_l2_entry(ci, OFLAG_ZERO)?;
            }
            return Ok(());
        }
        if let Some(e) = entry {
            if e & OFLAG_COMPRESSED != 0 {
                // Copy-on-write into a compressed cluster: inflate the old
                // cluster, allocate a fresh uncompressed cluster, then release
                // the host clusters that held the compressed representation.
                let mut w = vec![0u8; cs];
                self.read_cluster(ci, &mut w)?;
                w[in_cluster..in_cluster + data.len()].copy_from_slice(data);
                let nc = self.alloc_cluster(0)?;
                self.write_cluster_at(nc * self.cluster_size, &w)?;
                self.set_l2_entry(ci, nc * self.cluster_size | OFLAG_COPIED)?;
                let coffset = e & self.cluster_offset_mask;
                let nb_csectors = ((e >> self.csize_shift) & self.csize_mask) + 1;
                let csize = nb_csectors * COMPRESSED_SECTOR
                    - (coffset & (COMPRESSED_SECTOR - 1));
                let first = coffset / self.cluster_size;
                let last = (coffset + csize - 1) / self.cluster_size;
                for hc in first..=last {
                    if hc == nc || self.reserved.lock().unwrap().contains(&hc) {
                        continue;
                    }
                    let rc = self.refcount(hc)?;
                    if rc > 0 {
                        self.set_refcount(hc, rc - 1, 0)?;
                    }
                }
                return Ok(());
            }
        }
        let full = in_cluster == 0 && data.len() == cs;
        let mut buf = if full {
            vec![0u8; cs]
        } else {
            let mut w = vec![0u8; cs];
            self.read_cluster(ci, &mut w)?;
            w
        };
        buf[in_cluster..in_cluster + data.len()].copy_from_slice(data);
        let old_host = entry.map(|e| e & L2E_OFFSET_MASK).unwrap_or(0);
        let zero_flag = entry.map(|e| e & OFLAG_ZERO != 0).unwrap_or(false);
        let mut new_entry = None;
        if old_host != 0 {
            let host_cluster = old_host / self.cluster_size;
            let rc = self.refcount(host_cluster)?;
            if rc <= 1 && !zero_flag {
                self.write_cluster_at(old_host, &buf)?;
                if entry.unwrap() & OFLAG_COPIED == 0 {
                    new_entry = Some(old_host | OFLAG_COPIED);
                }
            } else {
                let nc = self.alloc_cluster(0)?;
                self.write_cluster_at(nc * self.cluster_size, &buf)?;
                if rc > 0 {
                    self.set_refcount(host_cluster, rc - 1, 0)?;
                }
                new_entry = Some(nc * self.cluster_size | OFLAG_COPIED);
            }
        } else {
            let nc = self.alloc_cluster(0)?;
            self.write_cluster_at(nc * self.cluster_size, &buf)?;
            new_entry = Some(nc * self.cluster_size | OFLAG_COPIED);
        }
        if let Some(e) = new_entry {
            self.set_l2_entry(ci, e)?;
        }
        Ok(())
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

    fn write_at(&self, buf: &[u8], offset: u64) -> Result<()> {
        if !self.writable {
            return Err(Error::new("qcow2: image is read-only"));
        }
        if offset
            .checked_add(buf.len() as u64)
            .map_or(true, |e| e > self.size)
        {
            return Err(Error::new("qcow2: write past end of virtual disk"));
        }
        let cs = self.cluster_size;
        let mut done = 0usize;
        while done < buf.len() {
            let pos = offset + done as u64;
            let ci = pos / cs;
            let in_cluster = (pos % cs) as usize;
            let n = ((cs - in_cluster as u64).min((buf.len() - done) as u64)) as usize;
            self.write_cluster_bytes(ci, in_cluster, &buf[done..done + n])?;
            done += n;
        }
        Ok(())
    }

    fn writable(&self) -> bool {
        self.writable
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
            ("writable".into(), self.writable.to_string()),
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

fn rc_get(blk: &[u8], pos: usize, width: u64) -> u64 {
    let off = pos * width as usize;
    match width {
        1 => blk[off] as u64,
        2 => rd_be16(blk, off) as u64,
        4 => rd_be32(blk, off) as u64,
        _ => rd_be64(blk, off),
    }
}

fn rc_put(blk: &mut [u8], pos: usize, width: u64, val: u64) {
    let off = pos * width as usize;
    match width {
        1 => blk[off] = val as u8,
        2 => blk[off..off + 2].copy_from_slice(&(val as u16).to_be_bytes()),
        4 => blk[off..off + 4].copy_from_slice(&(val as u32).to_be_bytes()),
        _ => blk[off..off + 8].copy_from_slice(&val.to_be_bytes()),
    }
}

fn read_vec_or_zero(dev: &dyn BlockDevice, off: u64, len: usize) -> Result<Vec<u8>> {
    read_vec(dev, off, len)
}
