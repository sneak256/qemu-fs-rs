// SPDX-License-Identifier: GPL-2.0-or-later
//! Shared harness for coverage-guided fuzzers (`fuzz/`, Atheris).
//!
//! Deliberately tiny: probe every container format, then walk the detected
//! filesystem with bounded reads. Panics are *not* caught here — libFuzzer and
//! Atheris must see them. The stable in-tree variant lives in
//! `tests/fuzz_malformed.rs`, which wraps the same calls in `catch_unwind`.

use crate::io::{BlockDevice, MemDevice};
use crate::{format, fs, partition};
use std::sync::Arc;

/// Run the full read stack over `data`. Errors are ignored; panics propagate.
pub fn exercise_bytes(data: &[u8]) {
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice::new(data.to_vec()));
    let _ = partition::parse(&dev);
    let _ = format::probe_dev(&*dev);
    for name in crate::supported_formats() {
        if let Ok(img) = format::open_dev(dev.clone(), name) {
            let mut buf = vec![0u8; 4096.min(img.size() as usize)];
            let _ = img.read_at(&mut buf, 0);
            exercise_super(&img);
            exercise_fs(img);
        }
    }
    exercise_fs(dev);
}

fn exercise_fs(dev: Arc<dyn BlockDevice>) {
    let Ok(fsys) = fs::detect(dev) else { return };
    // Walk directory entries up to depth 2 so files inside partitions/volumes
    // (e.g. APFS `/Data/...`) are exercised too, capped to bound runtime.
    let mut stack = vec![("/".to_string(), 0u32)];
    let mut seen = 0usize;
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = fsys.list(&dir) else { continue };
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
            let _ = fsys.stat(&e.path);
            let _ = fsys.read_range(&e.path, 0, 4096, true);
            let _ = fsys.read_range(&e.path, e.size.saturating_sub(8), 32, true);
            if e.size <= (1 << 20) {
                let _ = fsys.read_file(&e.path);
            }
            if let Ok(names) = fsys.list_xattr(&e.path) {
                for name in names.iter().take(8) {
                    let _ = fsys.get_xattr(&e.path, name);
                }
            }
        }
    }
}

fn exercise_super(dev: &Arc<dyn BlockDevice>) {
    let Ok(parts) = crate::android_super::scan(dev, None) else { return };
    for part in parts.iter().take(16) {
        let Ok(pdev) = part.device() else { continue };
        let mut buf = vec![0u8; 4096.min(pdev.size() as usize)];
        let _ = pdev.read_at(&mut buf, 0);
        let tail = pdev.size().saturating_sub(4096);
        let _ = pdev.read_at(&mut buf, tail);
        exercise_fs(pdev);
    }
}
