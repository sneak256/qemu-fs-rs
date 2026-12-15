// SPDX-License-Identifier: GPL-2.0-or-later
//! `qemu-fs` command line tool (cargo installs; the wheel ships the same
//! commands as a Python module under python/qemu_fs/cli.py).
//!
//! Examples:
//!   qemu-fs probe disk.qcow2
//!   qemu-fs ls disk.qcow2:/etc
//!   qemu-fs stat disk.qcow2:/etc/hostname
//!   qemu-fs setxattr disk.qcow2:/init security.selinux u:object_r:init_exec:s0 --nul
//!   qemu-fs import-tree disk.qcow2 ./rootfs /system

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
         every <file:/path> argument may also be given as <file> <path>\n\
         \n\
         read:\n\
         \x20 probe <file>                     list candidate formats\n\
         \x20 info <file>                      format metadata\n\
         \x20 partitions <file>                MBR/GPT partition table\n\
         \x20 fsinfo <file[:path]>             filesystem superblock metadata\n\
         \x20 ls <file[:path]>                 list a directory\n\
         \x20 stat <file:/path>                inode, nlink, mode, xattrs\n\
         \x20 cat <file:/path>                 write a file to stdout\n\
         \x20 walk <file[:path]> [--depth N]   recursive listing\n\
         \x20 extract <file> <dir>             extract the whole tree\n\
         \x20 xattr <file:/path>               list extended attributes\n\
         \x20 getxattr <file:/path> <name>     raw attribute value to stdout\n\
         \n\
         write:\n\
         \x20 put <file:/dest> <hostfile>      write a host file\n\
         \x20 import-tree <file:/dest> <dir>   copy a host directory tree\n\
         \x20 mkdir <file:/path>               create a directory\n\
         \x20 rm <file:/path>                  remove a file or empty directory\n\
         \x20 link <file:/src> <dst>           create a hard link\n\
         \x20 setxattr <file:/path> <name> <value>   set an xattr (--nul, --hex)\n\
         \x20 rmxattr <file:/path> <name>      remove an xattr\n\
         \x20 mkfs <file> <ext4|fat|fat12|fat16|fat32>  format a raw image\n\
         \x20   --size N                          size for a new raw image (K/M/G)\n\
         \x20   --label TEXT                      volume label\n\
         \x20   --fat-bits 12|16|32              force FAT type\n\
         \x20   --block-size 4096                ext4 block size\n\
         \x20   --force                           overwrite existing filesystem/data\n\
         \n\
         options:\n\
         \x20 --format F       force image format\n\
         \x20 --partition N    operate inside partition N\n\
         \x20 --preserve-xattr copy the source file's host xattrs on put\n\
         \x20 --backup         create image.bak before the first write\n\
         \x20 --replay-journal replay committed jbd2 blocks\n\
         \x20 --force-replay   replay even if journal checksums fail\n\
         \x20 --allow-backing  open qcow2 backing files (confined to image directory)\n"
    );
    ExitCode::from(2)
}

/// Split `image:/path` into (image, "/path"); a Windows drive letter is not
/// treated as a separator.
fn split_target(s: &str) -> (String, String) {
    if let Some(i) = s.find(':') {
        let (left, right) = (&s[..i], &s[i + 1..]);
        let drive = left.len() == 1
            && left.chars().next().map(|c| c.is_ascii_alphabetic()).unwrap_or(false)
            && (right.starts_with('/') || right.starts_with('\\'));
        if !drive {
            return (left.to_string(), right.to_string());
        }
    }
    (s.to_string(), "/".to_string())
}

/// Open the image and pick the filesystem: the whole device first, then the
/// first partition that parses.
fn open_fs(
    file: &str,
    fmt: Option<&str>,
    part: Option<usize>,
    replay: bool,
    force: bool,
    write: bool,
    allow_backing: bool,
) -> std::result::Result<fs::FsKind, String> {
    let dev = format::open_ext_opts(file, fmt, write || replay || force, allow_backing)
        .map_err(|e| e.to_string())?;
    let root: Arc<dyn qemu_fs::BlockDevice> = match part {
        Some(n) => {
            let parts = partition::parse(&dev);
            match parts.into_iter().find(|p| p.index == n) {
                Some(p) => Arc::new(SubDevice::new(dev.clone(), p.start, p.length, "partition")),
                None => return Err(format!("partition {n} not found")),
            }
        }
        None => dev.clone(),
    };
    let opts = qemu_fs::fs::ext::OpenOptions {
        replay_journal: replay,
        force,
    };
    if let Ok(f) = fs::detect_with(root, opts) {
        return Ok(f);
    }
    for p in partition::parse(&dev) {
        let sub: Arc<dyn qemu_fs::BlockDevice> =
            Arc::new(SubDevice::new(dev.clone(), p.start, p.length, "partition"));
        if let Ok(f) = fs::detect_with(sub, opts) {
            return Ok(f);
        }
    }
    Err("no supported filesystem found".to_string())
}

fn show_xattr(name: &str, value: &[u8]) {
    // SELinux labels and many other attributes carry a trailing NUL that is
    // not part of the readable text.
    let mut end = value.len();
    while end > 0 && value[end - 1] == 0 {
        end -= 1;
    }
    let body = &value[..end];
    match std::str::from_utf8(body) {
        Ok(t) if t.chars().all(|c| c.is_ascii_graphic() || c == ' ') => {
            println!("{name} = {:?}", t);
        }
        _ => {
            let hex: String = value.iter().map(|b| format!("{b:02x}")).collect();
            println!("{name} = 0x{hex}");
        }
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
    let mut mode_arg: Option<u16> = None;
    let mut preserve_xattr = false;
    let mut nul = false;
    let mut hex = false;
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
            "--mode" if i + 1 < args.len() => {
                mode_arg = u16::from_str_radix(args[i + 1].trim_start_matches("0o"), 8).ok();
                i += 2;
            }
            "--preserve-xattr" => {
                preserve_xattr = true;
                i += 1;
            }
            "--nul" => {
                nul = true;
                i += 1;
            }
            "--hex" => {
                hex = true;
                i += 1;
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

    let result: std::result::Result<(), String> = (|| {
        match cmd {
            "probe" => {
                for r in format::probe(target).map_err(|e| e.to_string())? {
                    println!("{}\tconfidence={}", r.format, r.confidence);
                }
            }
            "info" => {
                let (file, _) = split_target(target);
                let dev = format::open_ext_opts(&file, fmt.as_deref(), false, allow_backing)
                    .map_err(|e| e.to_string())?;
                println!("file:   {file}");
                println!("format: {}", dev.format_name());
                println!("size:   {} bytes ({} MiB)", dev.size(), dev.size() / 1048576);
                for (k, v) in dev.describe() {
                    println!("{:<24} {}", format!("{k}:"), v);
                }
            }
            "partitions" => {
                let (file, _) = split_target(target);
                let dev = format::open_ext_opts(&file, fmt.as_deref(), false, allow_backing)
                    .map_err(|e| e.to_string())?;
                let parts = partition::parse(&dev);
                if parts.is_empty() {
                    println!("no partition table found");
                }
                for p in parts {
                    println!(
                        "{:>2} {:<4} {:<28} start={:<12} len={:<12} {} {}",
                        p.index, p.scheme, p.kind, p.start, p.length, p.label, p.uuid
                    );
                }
            }
            "ls" | "stat" | "cat" | "walk" | "fsinfo" | "xattr" | "getxattr" => {
                let (file, path) = split_target(target);
                let fsk = open_fs(&file, fmt.as_deref(), part, replay, force, false, allow_backing)?;
                match cmd {
                    "fsinfo" => {
                        for (k, v) in fsk.info() {
                            println!("{:<24} {}", format!("{k}:"), v);
                        }
                    }
                    "ls" => {
                        for e in fsk.list(&path).map_err(|e| e.to_string())? {
                            println!(
                                "{:>10} {:<10} {}",
                                if e.is_dir { "-".to_string() } else { e.size.to_string() },
                                if e.is_dir {
                                    "dir"
                                } else if e.is_symlink {
                                    "link"
                                } else {
                                    "file"
                                },
                                e.path
                            );
                        }
                    }
                    "walk" => {
                        for e in fsk.walk(&path, depth).map_err(|e| e.to_string())? {
                            println!("{}", e.path);
                        }
                    }
                    "stat" => {
                        let e = fsk.stat_follow(&path, true).map_err(|x| x.to_string())?;
                        println!("path:  {}", e.path);
                        println!(
                            "type:  {}",
                            if e.is_dir {
                                "dir"
                            } else if e.is_symlink {
                                "symlink"
                            } else {
                                "file"
                            }
                        );
                        println!("inode: {}", e.inode);
                        match e.nlink {
                            Some(n) => println!("nlink: {n}"),
                            None => println!("nlink: n/a"),
                        }
                        println!("mode:  {:04o}", e.mode & 0o7777);
                        println!("size:  {}", e.size);
                        println!("mtime: {}", e.mtime);
                        if let Some(t) = e.link_target {
                            println!("link:  -> {t}");
                        }
                        match fsk.list_xattr(&path) {
                            Ok(names) if !names.is_empty() => {
                                for n in names {
                                    if let Ok(v) = fsk.get_xattr(&path, &n) {
                                        show_xattr(&n, &v);
                                    }
                                }
                            }
                            Ok(_) => println!("xattr: none"),
                            Err(_) => println!("xattr: n/a (filesystem has no extended attributes)"),
                        }
                    }
                    "xattr" => match fsk.list_xattr(&path) {
                        Ok(names) if names.is_empty() => println!("{path}: no extended attributes"),
                        Ok(names) => {
                            for n in names {
                                if let Ok(v) = fsk.get_xattr(&path, &n) {
                                    show_xattr(&n, &v);
                                }
                            }
                        }
                        Err(_) => println!("{path}: filesystem has no extended attributes"),
                    },
                    "getxattr" => {
                        let name = pos.get(1).ok_or("getxattr needs an attribute name")?;
                        let v = fsk.get_xattr(&path, name).map_err(|e| e.to_string())?;
                        use std::io::Write;
                        std::io::stdout().write_all(&v).map_err(|e| e.to_string())?;
                    }
                    _ => {
                        let data = fsk.read_file(&path).map_err(|e| e.to_string())?;
                        use std::io::Write;
                        std::io::stdout()
                            .write_all(&data)
                            .map_err(|e| e.to_string())?;
                    }
                }
            }
            "setxattr" | "rmxattr" | "rm" | "link" | "mkdir" | "put" | "import-tree" | "extract" => {
                let (file, path) = split_target(target);
                let fsk = open_fs(&file, fmt.as_deref(), part, replay, force, true, allow_backing)?;
                match cmd {
                    "mkdir" => fsk.mkdir(&path).map_err(|e| e.to_string())?,
                    "rm" => {
                        if path == "/" {
                            return Err("refusing to remove /".to_string());
                        }
                        fsk.remove(&path).map_err(|e| e.to_string())?
                    }
                    "link" => {
                        let dst = pos.get(1).ok_or("link needs a destination")?;
                        fsk.link(&path, dst).map_err(|e| e.to_string())?
                    }
                    "setxattr" => {
                        let name = pos.get(1).ok_or("setxattr needs a name and a value")?;
                        let text = pos.get(2).ok_or("setxattr needs a name and a value")?;
                        let mut value = if hex {
                            decode_hex(text)?
                        } else {
                            text.clone().into_bytes()
                        };
                        if nul {
                            value.push(0);
                        }
                        fsk.set_xattr(&path, name, &value).map_err(|e| e.to_string())?;
                        println!("set {name} on {path} ({} bytes)", value.len());
                    }
                    "rmxattr" => {
                        let name = pos.get(1).ok_or("rmxattr needs a name")?;
                        fsk.remove_xattr(&path, name).map_err(|e| e.to_string())?;
                        println!("removed {name} from {path}");
                    }
                    "put" => {
                        let src = pos.get(1).ok_or("put needs a host file")?;
                        let data = std::fs::read(src).map_err(|e| e.to_string())?;
                        fsk.write_file(&path, &data).map_err(|e| e.to_string())?;
                        if preserve_xattr {
                            copy_host_xattrs(&fsk, src, &path)?;
                        }
                        println!("wrote {src} to {path}");
                    }
                    "import-tree" => {
                        let src = pos.get(1).ok_or("import-tree needs a host directory")?;
                        let base = if path == "/" { "" } else { path.as_str() };
                        let n = fsk
                            .import_tree_to(std::path::Path::new(src), base)
                            .map_err(|e| e.to_string())?;
                        println!("imported {n} files/symlinks from {src} into {path}");
                    }
                    _ => {
                        let dest = pos.get(1).ok_or("extract needs a host directory")?;
                        let n = fsk
                            .extract(std::path::Path::new(dest))
                            .map_err(|e| e.to_string())?;
                        println!("extracted {n} entries to {dest}");
                    }
                }
            }
            "mkfs" => {
                if pos.len() < 2 {
                    return Err("mkfs needs <file> <ext4|fat|fat12|fat16|fat32>".to_string());
                }
                let path = &pos[0];
                let fstype = &pos[1];
                let mut created = false;
                if !std::path::Path::new(path).exists() {
                    let size = match size_arg.as_deref().and_then(parse_size) {
                        Some(n) if n > 0 => n,
                        _ => return Err("mkfs needs --size for a new raw image".to_string()),
                    };
                    let f = std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(path)
                        .map_err(|e| format!("cannot create {path}: {e}"))?;
                    f.set_len(size)
                        .map_err(|e| format!("cannot size {path}: {e}"))?;
                    created = true;
                } else if size_arg.is_some() {
                    return Err("--size is only used when creating a new raw image".to_string());
                }
                let fmt_name = if created {
                    "raw".to_string()
                } else {
                    format::probe(path)
                        .map_err(|e| e.to_string())?
                        .first()
                        .map(|x| x.format.to_string())
                        .unwrap_or_default()
                };
                let dev = format::open_ext_opts(path, Some(&fmt_name), true, false)
                    .map_err(|e| e.to_string())?;
                if !force {
                    if !partition::parse(&dev).is_empty() {
                        return Err("image has a partition table; pass --force to overwrite".to_string());
                    }
                    if let Ok(k) = fs::detect(dev.clone()) {
                        return Err(format!(
                            "image already contains {}; pass --force to overwrite",
                            k.kind()
                        ));
                    }
                    let mut head = [0u8; 4096];
                    if dev.read_at(&mut head, 0).is_ok() && head.iter().any(|&b| b != 0) {
                        return Err("image contains non-zero data; pass --force to overwrite".to_string());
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
                fs::mkfs::format(dev.as_ref(), fstype, &opts).map_err(|e| e.to_string())?;
                // Report what the image now probes as, not what was asked for:
                // a stale signature would otherwise be reported as success.
                let got = fs::detect(dev.clone())
                    .map_err(|e| format!("formatted image does not probe: {e}"))?
                    .kind();
                println!("formatted {path}: {got}");
            }
            _ => return Err(format!("unknown command: {cmd}")),
        }
        let _ = mode_arg;
        Ok(())
    })();

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(1)
        }
    }
}

fn decode_hex(text: &str) -> std::result::Result<Vec<u8>, String> {
    let t: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if t.len() % 2 != 0 {
        return Err("--hex value has an odd number of digits".to_string());
    }
    let mut out = Vec::with_capacity(t.len() / 2);
    let b = t.as_bytes();
    for i in (0..b.len()).step_by(2) {
        let s = std::str::from_utf8(&b[i..i + 2]).map_err(|e| e.to_string())?;
        out.push(u8::from_str_radix(s, 16).map_err(|e| e.to_string())?);
    }
    Ok(out)
}

#[cfg(unix)]
fn copy_host_xattrs(
    fsk: &fs::FsKind,
    src: &str,
    dest: &str,
) -> std::result::Result<usize, String> {
    use std::ffi::CString;
    let c = CString::new(src).map_err(|e| e.to_string())?;
    let len = unsafe { libc::listxattr(c.as_ptr(), std::ptr::null_mut(), 0) };
    if len <= 0 {
        return Ok(0);
    }
    let mut names = vec![0u8; len as usize];
    let len = unsafe {
        libc::listxattr(
            c.as_ptr(),
            names.as_mut_ptr() as *mut libc::c_char,
            names.len(),
        )
    };
    if len <= 0 {
        return Ok(0);
    }
    names.truncate(len as usize);
    let mut n = 0usize;
    for raw in names.split(|&b| b == 0).filter(|s| !s.is_empty()) {
        let Ok(cname) = CString::new(raw) else { continue };
        let need = unsafe { libc::getxattr(c.as_ptr(), cname.as_ptr(), std::ptr::null_mut(), 0) };
        if need < 0 {
            continue;
        }
        let mut val = vec![0u8; need as usize];
        let got = unsafe {
            libc::getxattr(
                c.as_ptr(),
                cname.as_ptr(),
                val.as_mut_ptr() as *mut libc::c_void,
                val.len(),
            )
        };
        if got < 0 {
            continue;
        }
        val.truncate(got as usize);
        let name = String::from_utf8_lossy(raw).into_owned();
        fsk.set_xattr(dest, &name, &val).map_err(|e| e.to_string())?;
        n += 1;
    }
    Ok(n)
}

#[cfg(not(unix))]
fn copy_host_xattrs(
    _fsk: &fs::FsKind,
    _src: &str,
    _dest: &str,
) -> std::result::Result<(), String> {
    Err("--preserve-xattr is only supported on unix hosts".to_string())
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