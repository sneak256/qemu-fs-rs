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
        "usage: qemu-fs <command> [args]\n\
         \n\
         commands:\n\
         \x20 probe <file>                     list candidate formats\n\
         \x20 info <file>                      format metadata\n\
         \x20 partitions <file>                MBR/GPT partition table\n\
         \x20 ls <file[:path]>                 list a directory\n\
         \x20 cat <file:/path>                 write a file to stdout\n\
         \x20 walk <file[:path]> [--depth N]   recursive listing\n\
         \x20 fsinfo <file[:path]>             filesystem superblock metadata\n\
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
            "--force-replay" => {
                replay = true;
                force = true;
                i += 1;
            }
            "--allow-backing" => {
                allow_backing = true;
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
    } else {
        usage()
    }
}
