// SPDX-License-Identifier: GPL-2.0-or-later
//! `qemu-fs` command line tool.
//!
//! Examples:
//!   qemu-fs probe disk.qcow2
//!   qemu-fs info disk.qcow2
//!   qemu-fs partitions disk.img
//!   qemu-fs ls disk.qcow2:/etc
//!   qemu-fs cat disk.qcow2:/etc/hostname
//!   qemu-fs walk disk.vmdk:/ --depth 3

use qemu_fs::format;
use qemu_fs::fs;
use qemu_fs::io::SubDevice;
use qemu_fs::partition;
use std::process::ExitCode;
use std::sync::Arc;

fn usage() -> ExitCode {
    eprintln!(
        "qemu-fs - read, write and format the filesystems inside disk images\n\
         (ext4/FAT/NTFS/EROFS/SquashFS in qcow2, raw, vmdk, vhdx; no root, no mount, no FUSE)\n\
         \n\
         usage: qemu-fs <command> [args]\n\
         \n\
         commands:\n\
         \x20 probe <file>                     list candidate formats\n\
         \x20 info <file>                      format metadata\n\
         \x20 partitions <file>                MBR/GPT partition table\n\
         \x20 ls <file[:path]>                 list a directory\n\
         \x20 cat <file:/path>                 write a file to stdout\n\
         \x20 walk <file[:path]> [--depth N]   recursive listing\n\
         \x20 fsinfo <file[:path]>             filesystem superblock metadata\n\
         \x20 mkfs <file> <ext4|fat|fat12|fat16|fat32>  format a raw image\n\
         \x20   --size N                          size for a new raw image (K/M/G)\n\
         \x20   --label TEXT                      volume label\n\
         \x20   --fat-bits 12|16|32              force FAT type\n\
         \x20   --block-size 4096                ext4 block size\n\
         \x20   --backup                          create image.bak before formatting\n\
         \x20   --force                           overwrite existing filesystem/data\n\
         \x20   --replay-journal                  replay committed jbd2 blocks\n\
         \x20   --force-replay                   replay even if journal checksums fail\n\
         \n\
         options:\n\
         \x20 --format F       force image format\n\
         \x20 --partition N    operate inside partition N\n\
         \x20 --allow-backing  open qcow2 backing files (confined to image directory)\n"
    );
    ExitCode::from(2)
}

fn split_target(s: &str) -> (String, String) {
    match s.split_once(':') {
        Some((f, p)) => (f.to_string(), p.to_string()),
        None => (s.to_string(), "/".to_string()),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        return usage();
    }
    let cmd = args[0].as_str();
    let mut fmt: Option<String> = None;
    let mut part: Option<usize> = None;
    let mut depth = 2usize;
    let mut replay = false;
    let mut force = false;
    let mut allow_backing = false;
    let mut size_arg: Option<String> = None;
    let mut label_arg: Option<String> = None;
    let mut fat_bits_arg: Option<u32> = None;
    let mut block_size_arg: Option<u32> = None;
    let mut backup = false;
    let mut pos: Vec<String> = Vec::new();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--format" if i + 1 < args.len() => {
                fmt = Some(args[i + 1].clone());
                i += 2;
            }
            "--partition" if i + 1 < args.len() => {
                part = args[i + 1].parse().ok();
                i += 2;
            }
            "--replay-journal" => {
                replay = true;
                i += 1;
            }
            "--force" | "--force-replay" => {
                replay = cmd != "mkfs";
                force = true;
                i += 1;
            }
            "--allow-backing" => {
                allow_backing = true;
                i += 1;
            }
            "--size" if i + 1 < args.len() => {
                size_arg = Some(args[i + 1].clone());
                i += 2;
            }
            "--label" if i + 1 < args.len() => {
                label_arg = Some(args[i + 1].clone());
                i += 2;
            }
            "--fat-bits" if i + 1 < args.len() => {
                fat_bits_arg = args[i + 1].parse().ok();
                i += 2;
            }
            "--block-size" if i + 1 < args.len() => {
                block_size_arg = args[i + 1].parse().ok();
                i += 2;
            }
            "--backup" => {
                backup = true;
                i += 1;
            }
            "--depth" if i + 1 < args.len() => {
                depth = args[i + 1].parse().unwrap_or(2);
                i += 2;
            }
            a => {
                pos.push(a.to_string());
                i += 1;
            }
        }
    }
    if pos.is_empty() {
        return usage();
    }
    let target = &pos[0];

    if cmd == "probe" {
        match format::probe(target) {
            Ok(v) => {
                for r in v {
                    println!("{}\tconfidence={}", r.format, r.confidence);
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::from(1)
            }
        }
    } else if cmd == "info" {
        let (file, _) = split_target(target);
        match format::open_ext_opts(&file, fmt.as_deref(), false, allow_backing) {
            Ok(dev) => {
                println!("file:   {file}");
                println!("format: {}", dev.format_name());
                println!("size:   {} bytes ({} MiB)", dev.size(), dev.size() / 1048576);
                for (k, v) in dev.describe() {
                    println!("{:<24} {}", format!("{k}:"), v);
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::from(1)
            }
        }
    } else if cmd == "partitions" {
        let (file, _) = split_target(target);
        match format::open_ext_opts(&file, fmt.as_deref(), false, allow_backing) {
            Ok(dev) => {
                let parts = partition::parse(&dev);
                if parts.is_empty() {
                    println!("no partition table found");
                }
                for p in parts {
                    println!(
                        "{:>2} {:<4} {:<28} start={:<12} len={:<12} {} {}",
                        p.index,
                        p.scheme,
                        p.kind,
                        p.start,
                        p.length,
                        p.label,
                        p.uuid
                    );
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::from(1)
            }
        }
    } else if cmd == "ls" || cmd == "cat" || cmd == "walk" || cmd == "fsinfo" {
        let (file, path) = split_target(target);
        // replaying the journal writes to the image, so it implies writable
        let dev = match format::open_ext_opts(
            &file,
            fmt.as_deref(),
            replay || force,
            allow_backing,
        ) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("error: {e}");
                return ExitCode::from(1);
            }
        };
        let root: Arc<dyn qemu_fs::BlockDevice> = if let Some(n) = part {
            let parts = partition::parse(&dev);
            match parts.into_iter().find(|p| p.index == n) {
                Some(p) => Arc::new(SubDevice::new(dev.clone(), p.start, p.length, "partition")),
                None => {
                    eprintln!("error: partition {n} not found");
                    return ExitCode::from(1);
                }
            }
        } else {
            dev.clone()
        };
        let opts = qemu_fs::fs::ext::OpenOptions { replay_journal: replay, force };
        let fsk = match fs::detect_with(root.clone(), opts) {
            Ok(f) => f,
            Err(_) => {
                // fall back to the first partition with a filesystem
                let mut found = None;
                for p in partition::parse(&dev) {
                    let sub: Arc<dyn qemu_fs::BlockDevice> =
                        Arc::new(SubDevice::new(dev.clone(), p.start, p.length, "partition"));
                    if let Ok(f) = fs::detect_with(sub, opts) {
                        found = Some(f);
                        break;
                    }
                }
                match found {
                    Some(f) => f,
                    None => {
                        eprintln!("error: no supported filesystem found");
                        return ExitCode::from(1);
                    }
                }
            }
        };
        let res: std::result::Result<(), String> = (|| {
            if cmd == "fsinfo" {
                for (k, v) in fsk.info() {
                    println!("{:<24} {}", format!("{k}:"), v);
                }
            } else if cmd == "ls" {
                for e in fsk.list(&path).map_err(|e| e.to_string())? {
                    println!(
                        "{:>10} {:<10} {}",
                        if e.is_dir { "-".to_string() } else { e.size.to_string() },
                        if e.is_dir { "dir" } else if e.is_symlink { "link" } else { "file" },
                        e.path
                    );
                }
            } else if cmd == "walk" {
                for e in fsk.walk(&path, depth).map_err(|e| e.to_string())? {
                    println!("{}", e.path);
                }
            } else {
                let data = fsk.read_file(&path).map_err(|e| e.to_string())?;
                use std::io::Write;
                let mut out = std::io::stdout();
                out.write_all(&data).map_err(|e| e.to_string())?;
            }
            Ok(())
        })();
        match res {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::from(1)
            }
        }
    } else if cmd == "mkfs" {
        if pos.len() < 2 {
            return usage();
        }
        let path = &pos[0];
        let fstype = &pos[1];
        let mut created = false;
        if !std::path::Path::new(path).exists() {
            let size = match size_arg.as_deref().and_then(parse_size) {
                Some(n) if n > 0 => n,
                _ => {
                    eprintln!("error: mkfs needs --size for a new raw image");
                    return ExitCode::from(1);
                }
            };
            let f = match std::fs::OpenOptions::new().write(true).create_new(true).open(path) {
                Ok(f) => f,
                Err(e) => { eprintln!("error: cannot create {path}: {e}"); return ExitCode::from(1); }
            };
            if let Err(e) = f.set_len(size) {
                eprintln!("error: cannot size {path}: {e}");
                return ExitCode::from(1);
            }
            created = true;
        } else if size_arg.is_some() {
            eprintln!("error: --size is only used when creating a new raw image");
            return ExitCode::from(1);
        }
        let fmt_name = if created {
            "raw".to_string()
        } else {
            match format::probe(path) {
                Ok(v) => v.first().map(|x| x.format.to_string()).unwrap_or_default(),
                Err(e) => { eprintln!("error: {e}"); return ExitCode::from(1); }
            }
        };
        let dev = match format::open_ext_opts(path, Some(&fmt_name), true, false) {
            Ok(d) => d,
            Err(e) => { eprintln!("error: {e}"); return ExitCode::from(1); }
        };
        if !force {
            if !partition::parse(&dev).is_empty() {
                eprintln!("error: image has a partition table; pass --force to overwrite");
                return ExitCode::from(1);
            }
            if let Ok(k) = fs::detect(dev.clone()) {
                eprintln!("error: image already contains {}; pass --force to overwrite", k.kind());
                return ExitCode::from(1);
            }
            let mut head = [0u8; 4096];
            if dev.read_at(&mut head, 0).is_ok() && head.iter().any(|&b| b != 0) {
                eprintln!("error: image contains non-zero data; pass --force to overwrite");
                return ExitCode::from(1);
            }
        }
        let dev: Arc<dyn qemu_fs::BlockDevice> = if backup {
            Arc::new(qemu_fs::io::BackupDevice::new(dev, std::path::PathBuf::from(path)))
        } else {
            dev
        };
        let opts = fs::mkfs::FormatOptions {
            label: label_arg.clone().unwrap_or_else(|| "QEMUFS".to_string()),
            block_size: block_size_arg.unwrap_or(4096),
            fat_bits: fat_bits_arg,
            uuid: None,
        };
        match fs::mkfs::format(dev.as_ref(), fstype, &opts) {
            Ok(()) => {
                // Report what the image now probes as, not what was asked for:
                // a stale signature would otherwise be reported as success.
                let got = match qemu_fs::fs::detect(dev.clone()) {
                    Ok(k) => k.kind(),
                    Err(e) => { eprintln!("error: formatted image does not probe: {e}"); return ExitCode::from(1); }
                };
                println!("formatted {path}: {got}");
                ExitCode::SUCCESS
            }
            Err(e) => { eprintln!("error: {e}"); ExitCode::from(1) }
        }
    } else {
        usage()
    }
}

fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim().to_ascii_lowercase();
    let (num, mult) = match s.as_bytes().last().copied() {
        Some(b'k') => (&s[..s.len() - 1], 1u64 << 10),
        Some(b'm') => (&s[..s.len() - 1], 1u64 << 20),
        Some(b'g') => (&s[..s.len() - 1], 1u64 << 30),
        _ => (s.as_str(), 1),
    };
    num.parse::<u64>().ok().map(|n| n * mult)
}
