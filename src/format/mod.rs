// SPDX-License-Identifier: GPL-2.0-or-later
//! Format probing and the image stack.

pub mod android_sparse;
pub mod bochs;
pub mod cloop;
pub mod dmg;
pub mod parallels;
pub mod qcow1;
pub mod qcow2;
pub mod qed;
pub mod vdi;
pub mod vhdx;
pub mod vmdk;
pub mod vpc;

use crate::io::*;
use std::sync::Arc;

pub const FORMATS: &[&str] = &[
    "raw", "qcow2", "qcow", "vmdk", "vdi", "vpc", "qed", "bochs", "cloop", "dmg", "parallels",
    "vhdx", "android_sparse",
];

pub struct ProbeResult {
    pub format: &'static str,
    pub confidence: u32,
}

/// Probe a file for every format QEMU's block layer knows about.
pub fn probe(path: &str) -> Result<Vec<ProbeResult>> {
    let dev = FileDevice::open(path)?;
    probe_dev(&dev)
}

pub fn probe_dev(dev: &dyn BlockDevice) -> Result<Vec<ProbeResult>> {
    let mut out = Vec::new();
    let size = dev.size();
    let head = read_vec(dev, 0, 512)?;
    let m32 = |o: usize| rd_le32(&head, o);
    let b32 = |o: usize| rd_be32(&head, o);

    // Android sparse image wrapper.
    if rd_le32(&head, 0) == android_sparse::SPARSE_MAGIC {
        out.push(ProbeResult { format: "android_sparse", confidence: 100 });
    }
    // qcow2 / qcow
    if b32(0) == 0x5146_49fb {
        match b32(4) {
            1 => out.push(ProbeResult { format: "qcow", confidence: 100 }),
            v if v >= 2 => out.push(ProbeResult { format: "qcow2", confidence: 100 }),
            _ => {}
        }
    }
    if &head[0..8] == b"vhdxfile" {
        out.push(ProbeResult { format: "vhdx", confidence: 100 });
    }
    if &head[0..6] == b"LUKS\xba\xbe" {
        out.push(ProbeResult { format: "luks", confidence: 100 });
    }
    if rd_le32(&head, 64) == 0xbeda_107f {
        out.push(ProbeResult { format: "vdi", confidence: 100 });
    }
    if &head[0..8] == b"conectix" {
        out.push(ProbeResult { format: "vpc", confidence: 100 });
    }
    if size >= 512 {
        let tail = read_vec(dev, size - 512, 512)?;
        if &tail[0..8] == b"conectix" {
            out.push(ProbeResult { format: "vpc", confidence: 100 });
        }
        if &tail[0..4] == b"koly" {
            out.push(ProbeResult { format: "dmg", confidence: 100 });
        }
    }
    if m32(0) == 0x564d_444b {
        out.push(ProbeResult { format: "vmdk", confidence: 100 });
    } else {
        let t = String::from_utf8_lossy(&head[..head.len().min(512)]).to_string();
        if t.starts_with("# Disk DescriptorFile") || t.contains("createType=\"monolithicSparse\"") {
            out.push(ProbeResult { format: "vmdk", confidence: 100 });
        }
    }
    if rd_le32(&head, 0) == 0x0044_4551 {
        out.push(ProbeResult { format: "qed", confidence: 100 });
    }
    if &head[0..22] == b"Bochs Virtual HD Image" {
        out.push(ProbeResult { format: "bochs", confidence: 100 });
    }
    {
        let t = String::from_utf8_lossy(&head);
        if t.starts_with("#!") && t.contains("cloop") {
            out.push(ProbeResult { format: "cloop", confidence: 100 });
        }
    }
    if &head[0..16] == b"WithoutFreeSpace" || &head[0..16] == b"WithouFreSpacExt" {
        out.push(ProbeResult { format: "parallels", confidence: 100 });
    }
    // raw: lowest priority, only if nothing else matched
    if out.is_empty() {
        out.push(ProbeResult { format: "raw", confidence: 1 });
    }
    let _ = m32;
    Ok(out)
}

fn open_with(
    dev: Arc<dyn BlockDevice>,
    format: &str,
    base_dir: Option<&std::path::Path>,
    depth: u32,
    allow_backing: bool,
) -> Result<Arc<dyn BlockDevice>> {
    let d: Arc<dyn BlockDevice> = match format {
        "raw" => dev,
        "qcow2" => Arc::new(qcow2::Qcow2::open_with_opts(
            dev,
            base_dir,
            depth,
            allow_backing,
        )?),
        "qcow" => Arc::new(qcow1::Qcow1::open(dev)?),
        "vmdk" => Arc::new(vmdk::Vmdk::open(dev)?),
        "vdi" => Arc::new(vdi::Vdi::open(dev)?),
        "vpc" => Arc::new(vpc::Vpc::open(dev)?),
        "qed" => Arc::new(qed::Qed::open(dev)?),
        "bochs" => Arc::new(bochs::Bochs::open(dev)?),
        "cloop" => Arc::new(cloop::Cloop::open(dev)?),
        "dmg" => Arc::new(dmg::Dmg::open(dev)?),
        "parallels" => Arc::new(parallels::Parallels::open(dev)?),
        "vhdx" => Arc::new(vhdx::Vhdx::open(dev)?),
        "android_sparse" => Arc::new(android_sparse::AndroidSparse::open(dev)?),
        other => return Err(Error::new(format!("unsupported format '{other}'"))),
    };
    Ok(d)
}

/// Open an image, auto-detecting the format ("auto") or forcing one.
/// Open an image read-only.
pub fn open(path: &str, format: Option<&str>) -> Result<Arc<dyn BlockDevice>> {
    open_path(std::path::Path::new(path), format, 0)
}

/// Open an image, optionally asking for write access. `writable` never
/// degrades silently: an unwritable file is an error.
pub fn open_ext(
    path: &str,
    format: Option<&str>,
    writable: bool,
) -> Result<Arc<dyn BlockDevice>> {
    open_path_ext(std::path::Path::new(path), format, 0, writable)
}

/// Open an image with an explicit policy for qcow2 backing files.
///
/// `allow_backing` defaults to false everywhere else: a backing name is
/// image-controlled, so opening it is a separate trust decision. When true,
/// the resolved backing path must still stay below the image directory.
pub fn open_ext_opts(
    path: &str,
    format: Option<&str>,
    writable: bool,
    allow_backing: bool,
) -> Result<Arc<dyn BlockDevice>> {
    open_path_ext_opts(std::path::Path::new(path), format, 0, writable, allow_backing)
}

/// Open a path, passing the directory down to formats that need to resolve
/// relative children (qcow2 backing files).
pub fn open_path(
    path: &std::path::Path,
    format: Option<&str>,
    depth: u32,
) -> Result<Arc<dyn BlockDevice>> {
    open_path_ext(path, format, depth, false)
}

pub fn open_path_ext(
    path: &std::path::Path,
    format: Option<&str>,
    depth: u32,
    writable: bool,
) -> Result<Arc<dyn BlockDevice>> {
    open_path_ext_opts(path, format, depth, writable, false)
}

pub fn open_path_ext_opts(
    path: &std::path::Path,
    format: Option<&str>,
    depth: u32,
    writable: bool,
    allow_backing: bool,
) -> Result<Arc<dyn BlockDevice>> {
    // wrap the raw file in an LRU block cache so repeated small reads stop
    // hammering the OS with one pread per 512 bytes
    let file: Arc<dyn BlockDevice> =
        CachedDevice::wrap(Arc::new(FileDevice::open_with(path, writable)?));
    let fmt = match format {
        Some(f) if f != "auto" => f.to_string(),
        _ => {
            let res = probe_dev(&*file)?;
            res.first()
                .map(|p| p.format.to_string())
                .ok_or_else(|| Error::new("cannot detect image format"))?
        }
    };
    let dev = open_with(file, &fmt, path.parent(), depth, allow_backing)?;
    // A writable open must not degrade into a silently read-only image: the
    // format layer only implements block writes for raw images.
    if writable && !dev.writable() {
        return Err(Error::new(format!(
            "{fmt}: writable open is not supported; only raw images can be written in place"
        )));
    }
    Ok(dev)
}

/// Open an already-open device with an explicit format.
pub fn open_dev(dev: Arc<dyn BlockDevice>, format: &str) -> Result<Arc<dyn BlockDevice>> {
    open_with(dev, format, None, 0, false)
}
