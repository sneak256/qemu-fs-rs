// SPDX-License-Identifier: GPL-2.0-or-later
//! Malformed-image smoke fuzzing.
//!
//! Every case wraps the whole stack (probe → format reader → filesystem
//! detect → directory walk → file reads) in `catch_unwind`: a corrupted image
//! may return any error, but it must never panic. The mutations are
//! deterministic (xorshift seed), so a failure is reproducible by re-running
//! the test with the printed case number.
//!
//! Run with `cargo test --release --test fuzz_malformed -- --nocapture`.
//! For coverage-guided fuzzing see `fuzz/` (cargo-fuzz) and
//! `fuzz/atheris_qemu_fs.py`.

use qemu_fs::io::{BlockDevice, MemDevice};
use qemu_fs::partition;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;

fn rng(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

fn rand_u32(st: &mut u64, n: u32) -> u32 {
    (rng(st) % n as u64) as u32
}

/// Walk everything reachable from the detected filesystem. Bounded (depth 1,
/// 64 entries) so one case cannot take minutes.
fn exercise_fs(dev: Arc<dyn BlockDevice>) {
    let Ok(fs) = qemu_fs::fs::detect(dev) else { return };
    let mut stack = vec![("/".to_string(), 0u32)];
    let mut seen = 0usize;
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = fs.list(&dir) else { continue };
        for e in entries.iter().take(64) {
            if seen >= 128 {
                break;
            }
            seen += 1;
            if e.is_dir {
                if depth < 2 {
                    stack.push((e.path.clone(), depth + 1));
                }
                continue;
            }
            let _ = fs.stat(&e.path);
            let _ = fs.read_range(&e.path, 0, 4096, true);
            let _ = fs.read_range(&e.path, e.size.saturating_sub(8), 32, true);
            if e.size <= (1 << 20) {
                let _ = fs.read_file(&e.path);
            }
            if let Ok(names) = fs.list_xattr(&e.path) {
                for name in names.iter().take(8) {
                    let _ = fs.get_xattr(&e.path, name);
                }
            }
        }
    }
}

fn exercise_super(dev: &Arc<dyn BlockDevice>) {
    let Ok(parts) = qemu_fs::android_super::scan(dev, None) else { return };
    for part in parts.iter().take(16) {
        let Ok(pdev) = part.device() else { continue };
        let mut buf = vec![0u8; 4096.min(pdev.size() as usize)];
        let _ = pdev.read_at(&mut buf, 0);
        let tail = pdev.size().saturating_sub(4096);
        let _ = pdev.read_at(&mut buf, tail);
        exercise_fs(pdev);
    }
}

fn exercise_image(bytes: Vec<u8>, container: Option<&str>) -> bool {
    catch_unwind(AssertUnwindSafe(move || {
        let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice::new(bytes));
        let _ = partition::parse(&dev);
        let _ = qemu_fs::format::probe_dev(&*dev);
        match container {
            Some(name) => {
                if let Ok(img) = qemu_fs::format::open_dev(dev.clone(), name) {
                    let mut buf = vec![0u8; 4096.min(img.size() as usize)];
                    let _ = img.read_at(&mut buf, 0);
                    exercise_super(&img);
                    exercise_fs(img);
                }
            }
            None => {
                for name in qemu_fs::supported_formats() {
                    if let Ok(img) = qemu_fs::format::open_dev(dev.clone(), name) {
                        let mut buf = vec![0u8; 4096.min(img.size() as usize)];
                        let _ = img.read_at(&mut buf, 0);
                        exercise_super(&img);
                        exercise_fs(img);
                    }
                }
            }
        }
        exercise_fs(dev);
    }))
    .is_ok()
}

/// Byte ranges a reader trusts without a checksum: magic, version, cluster and
/// table geometry, superblock fields, FAT BPB. Corrupting these is far more
/// productive than uniform random flips.
fn hotspots(name: &str) -> &'static [(usize, usize)] {
    match name {
        "qcow2" | "qcow" | "qcow2_snap" => &[
            (0, 8), (8, 4), (12, 4), (16, 8), (20, 4), (24, 4), (32, 4), (40, 8),
            (48, 8), (72, 8), (80, 4), (96, 8), (104, 8),
        ],
        "ext4" | "ext2" => &[
            (1024, 120), (1024 + 0x18, 4), (1024 + 0x20, 4), (1024 + 0x24, 4),
            (1024 + 0x28, 4), (1024 + 0x54, 4), (1024 + 0x58, 2), (1024 + 0x5c, 4),
            (1024 + 0x60, 4), (1024 + 0x64, 4), (2048, 64), (4096, 64), (8192, 64),
        ],
        "fat" => &[(0, 64), (11, 2), (13, 1), (14, 2), (16, 1), (17, 2), (19, 2),
                   (22, 2), (32, 4), (36, 4), (39, 4), (43, 4), (510, 2)],
        "erofs" => &[(0, 64), (1024, 128), (1024 + 4, 4), (1024 + 8, 4)],
        "iso" => &[(16 * 2048, 190), (16 * 2048 + 128, 4), (21 * 2048, 80)],
        "android-sparse" | "android-sparse-crc" | "erofs-sparse" | "android-super-sparse" => &[(0, 28)],
        "android-super" => &[(4096, 52), (8192, 52), (12288, 256), (12288 + 4096, 256)],
        "squashfs" | "squashfs-nofrag" => &[(0, 96), (32, 8), (64, 32)],
        "vpc" => &[(0, 512)],
        "vhdx" => &[(0, 64), (64, 512)],
        "vmdk" => &[(0, 512), (512, 512)],
        _ => &[(0, 512)],
    }
}

fn mutate(seed: &[u8], name: &str, st: &mut u64, case: u64) -> Vec<u8> {
    let mut buf = seed.to_vec();
    let kind = rand_u32(st, 10);
    let spots = hotspots(name);
    if buf.is_empty() {
        return buf;
    }
    match kind {
        // targeted field damage
        0..=3 => {
            let n = 1 + rand_u32(st, 6);
            for _ in 0..n {
                let (off, len) = spots[rand_u32(st, spots.len() as u32) as usize];
                if off >= buf.len() {
                    continue;
                }
                let span = len.max(1).min(buf.len() - off);
                let at = off + rand_u32(st, span as u32) as usize;
                buf[at] ^= 1 << rand_u32(st, 8);
            }
        }
        // random flips anywhere
        4..=5 => {
            let n = 1 + rand_u32(st, 32);
            for _ in 0..n {
                let at = rand_u32(st, buf.len() as u32) as usize;
                buf[at] = rng(st) as u8;
            }
        }
        // truncation: headers advertise more than the file holds
        6..=7 => {
            let keep = rand_u32(st, buf.len() as u32) as usize + 1;
            buf.truncate(keep);
        }
        // zero a whole region
        8 => {
            let (off, len) = spots[rand_u32(st, spots.len() as u32) as usize];
            if off < buf.len() {
                let end = (off + len.max(4)).min(buf.len());
                for b in &mut buf[off..end] {
                    *b = 0;
                }
            }
        }
        // append garbage (readers must not trust the trailing bytes)
        _ => {
            let extra = rand_u32(st, 256) as usize + 1;
            for _ in 0..extra {
                buf.push(rng(st) as u8);
            }
        }
    }
    let _ = case;
    buf
}

struct Seed {
    label: &'static str,
    container: Option<&'static str>,
    bytes: Vec<u8>,
}

fn load(path: &str) -> Vec<u8> {
    std::fs::read(path).unwrap_or_default()
}

/// Full seeds: a valid image per family. Missing fixtures (sdist installs drop
/// the big ones) simply shrink the corpus instead of failing the test.

/// Minimal valid ISO 9660 image (PVD + terminator + root directory) for fuzzing.
fn minimal_iso() -> Vec<u8> {
    let mut iso = vec![0u8; 32 * 2048];
    let sec16 = 16 * 2048;
    iso[sec16] = 1;
    iso[sec16 + 1..sec16 + 6].copy_from_slice(b"CD001");
    iso[sec16 + 6] = 1;
    iso[sec16 + 40..sec16 + 47].copy_from_slice(b"FUZZISO");
    iso[sec16 + 80..sec16 + 84].copy_from_slice(&32u32.to_le_bytes());
    iso[sec16 + 84..sec16 + 88].copy_from_slice(&32u32.to_be_bytes());
    iso[sec16 + 128..sec16 + 130].copy_from_slice(&2048u16.to_le_bytes());
    iso[sec16 + 130..sec16 + 132].copy_from_slice(&2048u16.to_be_bytes());
    iso[sec16 + 140..sec16 + 144].copy_from_slice(&19u32.to_le_bytes());
    iso[sec16 + 148..sec16 + 152].copy_from_slice(&20u32.to_le_bytes());
    let mut rec = [0u8; 34];
    rec[0] = 34;
    rec[2..6].copy_from_slice(&21u32.to_le_bytes());
    rec[6..10].copy_from_slice(&21u32.to_be_bytes());
    rec[10..14].copy_from_slice(&2048u32.to_le_bytes());
    rec[14..18].copy_from_slice(&2048u32.to_be_bytes());
    rec[18..25].copy_from_slice(&[126, 1, 1, 0, 0, 0, 0]);
    rec[25] = 2;
    rec[28..30].copy_from_slice(&1u16.to_le_bytes());
    rec[30..32].copy_from_slice(&1u16.to_be_bytes());
    rec[32] = 1;
    rec[33] = 0;
    iso[sec16 + 156..sec16 + 190].copy_from_slice(&rec);
    let sec17 = 17 * 2048;
    iso[sec17] = 255;
    iso[sec17 + 1..sec17 + 6].copy_from_slice(b"CD001");
    iso[sec17 + 6] = 1;
    let root = 21 * 2048;
    iso[root..root + 34].copy_from_slice(&rec);
    let mut dotdot = rec;
    dotdot[33] = 1;
    iso[root + 34..root + 68].copy_from_slice(&dotdot);
    iso
}

fn seeds() -> Vec<Seed> {
    let base = "tests/images";
    let mut out = vec![Seed { label: "iso", container: Some("raw"), bytes: minimal_iso() }];
    for (file, label, container) in [
        ("disk.qcow2", "qcow2", Some("qcow2")),
        ("disk.qcow", "qcow", Some("qcow")),
        ("disk.vdi", "vdi", Some("vdi")),
        ("disk_fixed.vpc", "vpc", Some("vpc")),
        ("disk.vpc", "vpc-sparse", Some("vpc")),
        ("disk.vmdk", "vmdk", Some("vmdk")),
        ("disk.vhdx", "vhdx", Some("vhdx")),
        ("disk.qed", "qed", Some("qed")),
        ("disk.bochs", "bochs", Some("bochs")),
        ("disk.cloop", "cloop", Some("cloop")),
        ("disk_zlib.dmg", "dmg", Some("dmg")),
        ("disk.parallels", "parallels", Some("parallels")),
        ("erofs.img", "erofs", Some("raw")),
        ("sq_xz.img", "squashfs", Some("raw")),
        ("sq_nofrag.img", "squashfs-nofrag", Some("raw")),
        ("erofs_compact_14bit.img", "erofs-compact", Some("raw")),
        ("erofs_lz4.img", "erofs-lz4", Some("raw")),
        ("erofs_chunk.img", "erofs-chunk", Some("raw")),
        ("android_sparse.img", "android-sparse", Some("android_sparse")),
        ("android_sparse_crc.img", "android-sparse-crc", Some("android_sparse")),
        ("erofs_sparse.img", "erofs-sparse", Some("android_sparse")),
        ("super.img", "android-super", Some("raw")),
        ("super_sparse.img", "android-super-sparse", Some("android_sparse")),
    ] {
        let p = format!("{base}/{file}");
        if std::path::Path::new(&p).exists() {
            out.push(Seed { label, container, bytes: load(&p) });
        }
    }
    // ext4 and FAT are filesystems inside raw images; keep the first 8 MiB of
    // FAT (boot sector + FAT) instead of the full 64 MiB fixture.
    for (file, label) in [("ext4_inline.img", "ext4"), ("ext4.img", "ext4")] {
        let p = format!("{base}/{file}");
        if std::path::Path::new(&p).exists() {
            out.push(Seed { label, container: Some("raw"), bytes: load(&p) });
        }
    }
    if std::path::Path::new(&format!("{base}/fat32.img")).exists() {
        let mut b = load(&format!("{base}/fat32.img"));
        b.truncate(8 << 20);
        out.push(Seed { label: "fat", container: Some("raw"), bytes: b });
    }
    // APFS seeds are optional: point FUZZ_APFS_DIR at the directory produced
    // by `python3 tests/make_apfs.py`, or drop images into tests/images.
    let apfs_dir = std::env::var("FUZZ_APFS_DIR").unwrap_or_else(|_| base.to_string());
    for (file, label) in [
        ("apfs_basic.img", "apfs-basic"),
        ("apfs_sealed.img", "apfs-sealed"),
        ("apfs_collide.img", "apfs-collide"),
        ("apfs_biginode.img", "apfs-biginode"),
        ("apfs_unicode.img", "apfs-unicode"),
        ("apfs_huge_size.img", "apfs-huge-size"),
        ("apfs_cmp_huge.img", "apfs-cmp-huge"),
        ("apfs_xattr_huge.img", "apfs-xattr-huge"),
    ] {
        let p = format!("{apfs_dir}/{file}");
        if std::path::Path::new(&p).exists() {
            out.push(Seed { label, container: Some("raw"), bytes: load(&p) });
        }
    }
    if let Ok(p) = std::env::var("FUZZ_DMG") {
        if std::path::Path::new(&p).exists() {
            out.push(Seed { label: "dmg-real", container: Some("dmg"), bytes: load(&p) });
        }
    }
    out
}

#[test]
fn malformed_images_never_panic() {
    let seeds = seeds();
    assert!(!seeds.is_empty(), "no fixtures found; run from the crate root");
    let mut st = 0x9E37_79B9_7F4A_7C15u64;
    let per_seed = std::env::var("FUZZ_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(120u32);
    let mut cases = 0u64;
    let only = std::env::var("FUZZ_ONLY").ok();
    let trace = std::env::var_os("FUZZ_TRACE").is_some();
    for seed in &seeds {
        if let Some(ref want) = only {
            if !want.split(',').any(|w| w == seed.label) {
                continue;
            }
        }
        println!("seed {} ({} bytes)", seed.label, seed.bytes.len());
        for i in 0..per_seed {
            if trace {
                println!("  case {i}");
            }
            let bytes = mutate(&seed.bytes, seed.label, &mut st, i as u64);
            let ok = exercise_image(bytes.clone(), seed.container);
            if !ok {
                if std::env::var_os("DUMP_FAIL").is_some() {
                    let name = format!("/tmp/fuzz_fail_{}_{}.img", seed.label, i);
                    let _ = std::fs::write(&name, &bytes);
                    println!("dumped {name}");
                }
                panic!("panic while fuzzing {} (case {i}); seed a={:#x}", seed.label, st);
            }
            cases += 1;
        }
    }
    println!("fuzz_malformed: {cases} mutated images, 0 panics");
}
