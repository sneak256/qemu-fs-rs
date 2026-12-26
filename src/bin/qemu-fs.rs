// SPDX-License-Identifier: GPL-2.0-or-later
//! `qemu-fs` command line tool (cargo installs; the wheel ships the same
//! commands as a Python module under python/qemu_fs/cli.py).
//!
//! Examples:
//!   qemu-fs probe disk.qcow2
//!   qemu-fs ls disk.qcow2:/etc
//!   qemu-fs ls disk.qcow2 /etc          # same thing
//!   qemu-fs stat disk.qcow2:/etc/hostname
//!   qemu-fs stat --json disk.qcow2:/init
//!   qemu-fs setxattr disk.qcow2:/init security.selinux u:object_r:init_exec:s0 --nul
//!   qemu-fs import-tree disk.qcow2:/system ./rootfs

use qemu_fs::android_super;
use qemu_fs::format;
use qemu_fs::fs;
use qemu_fs::lvm;
use qemu_fs::io::{BackupDevice, SubDevice};
use qemu_fs::partition;
use std::process::ExitCode;
use std::sync::Arc;

fn usage() -> ExitCode {
    eprintln!(
        "qemu-fs - read, write and format the filesystems inside disk images\n\
         (ext4/FAT/exFAT/NTFS/EROFS/ISO9660/SquashFS/APFS in qcow2, raw, vmdk, vhdx, Android sparse; ext4/FAT/NTFS/EROFS/ISO9660 read-write; exFAT/SquashFS/APFS read-only; mkfs formats ext4/FAT/EROFS/ISO9660; LVM2 and Android super partitions; no root, no mount, no FUSE)\n\
         \n\
         usage: qemu-fs <command> [args]\n\
         \n\
         every <file:/path> argument may also be given as <file> <path>\n\
         \n\
         read:\n\
         \x20 probe <file>                     list candidate formats\n\
         \x20 info <file>                      format metadata\n\
         \x20 partitions <file>                MBR/GPT partition table\n\
         \x20 lvs <file>                       list LVM2 logical volumes\n\
         \x20 superls <file>                   list Android super logical partitions\n\
         \x20 fsinfo <file[:path]>             filesystem superblock metadata\n\
         \x20 ls <file[:path]>                 list a directory\n\
         \x20 stat <file:/path>                inode, nlink, mode, xattrs\n\
         \x20 cat <file:/path>                 write a file to stdout\n\
         \x20 walk <file[:path]> [--depth N]   recursive listing (default depth 2)\n\
         \x20 extract <file> <dir>             extract the whole tree (safe symlink defaults)\n\
         \x20   --allow-symlinks              keep safe relative symlinks\n\
         \x20   --allow-absolute-symlinks     keep absolute symlink targets (chroot images)\n\
         \x20   --overwrite                    replace existing regular files\n\
         \x20   --no-preserve                  do not restore mode/mtime\n\
         \x20 xattr <file:/path>               list extended attributes\n\
         \x20 getxattr <file:/path> <name>     raw attribute value to stdout\n\
         \x20 streams <file:/path>             list data streams (NTFS ADS)\n\
         \x20 getstream <file:/path> <name>    raw alternate data stream to stdout\n\
         \n\
         write:\n\
         \x20 put <file:/dest> <hostfile>      copy host file -> image:/dest\n\
         \x20 put <file> <hostfile> <dest>     same, destination as separate arg (order: hostfile, then image-dest)\n\
         \x20 import-tree <file:/dest> <dir>   copy a host directory tree (creates dest if missing; --overwrite/--skip-existing)\n\
         \x20 mkdir <file:/path> [-p|--parents] [--mode 755]  create a directory\n\
         \x20 rm <file:/path>                  remove a file or empty directory\n\
         \x20 link <file:/src> <dst>           create a hard link\n\
         \x20 rename <file:/src> <dst>         rename or move a file/directory\n\
         \x20 chmod <file:/path> <mode>        change permission bits (octal)\n\
         \x20 truncate <file:/path> <size>     truncate or sparsely extend a file\n\
         \x20 symlink <file:/link> <target>    create a symbolic link\n\
         \x20 readlink <file:/path>            print a symbolic link target\n\
         \x20 setxattr <file:/path> <name> <value>   set an xattr (--nul, --hex)\n\
         \x20 rmxattr <file:/path> <name>      remove an xattr\n\
         \x20 setstream <file:/path> <name> <value>  set an ADS (--nul, --hex)\n\
         \x20 putstream <file:/path> <name> <hostfile>  write a host file to an ADS\n\
         \x20 truncstream <file:/path> <name> <size>  truncate or extend an ADS\n\
         \x20 rmstream <file:/path> <name>     remove a named ADS\n\
         \x20 mkfs <file> <ext4|fat|fat12|fat16|fat32|erofs|iso|iso9660>  format a raw image\n\
         \x20   --size N                          size for a new raw image (K/M/G)\n\
         \x20   --label TEXT                      volume label\n\
         \x20   --fat-bits 12|16|32              force FAT type\n\
         \x20   --block-size 4096                ext4/erofs block size (4096 only)\n\
         \x20   --force                           overwrite existing filesystem/data\n\
         \n\
         options:\n\
         \x20 --json           machine readable output (read/inspection commands)\n\
         \x20 --version        print the version\n\
         \x20 --format F       force image format\n\
         \x20 --partition N    operate inside partition N\n\
         \x20 --lv NAME        operate inside LVM2 logical volume NAME (or vg/name)\n\
         \x20 --super-partition NAME  operate inside Android super logical partition NAME\n\
         \x20 --super-slot N   Android super metadata slot index\n\
         \x20 --no-follow      stat the symlink itself\n\
         \x20 --xattr NAME=VALUE  set an xattr on put (repeatable)\n\
         \x20 --preserve-xattr copy the source file's host xattrs on put\n\
         \x20 --no-xattr-note  do not warn when put drops host xattrs\n\
         \x20 --backup         create image.bak before first write (reuses existing image.bak)\n\
         \x20 --backup-strict  refuse to write if image.bak already exists\n\
         \x20 --replay-journal replay committed jbd2 blocks\n\
         \x20 --force-replay   replay even if journal checksums fail\n\
         \x20 --allow-backing  open qcow2 backing files (confined to image directory)\n"
    );
    ExitCode::from(2)
}

/// Split `image:/path` into (image, "/path").
///
/// Only `:/` separates: a bare colon is legal in file names (`disk:1.img`,
/// ISO timestamps) and a Windows drive letter is not a separator either.
fn split_target(s: &str) -> (String, Option<String>) {
    if let Some(i) = s.find(":/") {
        let left = &s[..i];
        let right = &s[i + 1..];
        let drive = left.len() == 1
            && left.chars().next().map(|c| c.is_ascii_alphabetic()).unwrap_or(false);
        if !drive {
            return (left.to_string(), Some(right.to_string()));
        }
    }
    (s.to_string(), None)
}

/// `image:/path` plus trailing positionals, with the embedded path first.
fn resolve(target: &str, rest: &[String]) -> (String, Vec<String>) {
    let (img, embedded) = split_target(target);
    let mut v = Vec::new();
    if let Some(p) = embedded {
        v.push(p);
    }
    v.extend(rest.iter().cloned());
    (img, v)
}

fn norm_guest_path(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for c in path.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(c),
        }
    }
    format!("/{}", parts.join("/"))
}

/// `put` / `import-tree`: the embedded path is the destination in the image,
/// so `image:/dest hostfile` has one trailing argument.
fn resolve_put(target: &str, rest: &[String]) -> std::result::Result<(String, String, String), String> {
    let (img, embedded) = split_target(target);
    match embedded {
        Some(p) => {
            if rest.len() != 1 {
                return Err("give either `<image> <hostfile> <image-dest>` or `<image>:/<image-dest> <hostfile>`".to_string());
            }
            Ok((img, rest[0].clone(), p))
        }
        None => {
            if rest.len() != 2 {
                return Err("give either `<image> <hostfile> <image-dest>` or `<image>:/<image-dest> <hostfile>`".to_string());
            }
            Ok((img, rest[0].clone(), rest[1].clone()))
        }
    }
}

/// `link`: the embedded path is the source, so `image:/src dst` has one
/// trailing argument.
fn resolve_link(target: &str, rest: &[String]) -> std::result::Result<(String, String, String), String> {
    let (img, embedded) = split_target(target);
    match embedded {
        Some(p) => {
            if rest.len() != 1 {
                return Err("give either image:/src dst or image src dst".to_string());
            }
            Ok((img, p, rest[0].clone()))
        }
        None => {
            if rest.len() != 2 {
                return Err("give either image:/src dst or image src dst".to_string());
            }
            Ok((img, rest[0].clone(), rest[1].clone()))
        }
    }
}

/// Open the image and pick the filesystem: the whole device first, then the
/// first partition that parses.
fn open_fs(
    file: &str,
    fmt: Option<&str>,
    part: Option<usize>,
    lv: Option<&str>,
    super_part: Option<&str>,
    super_slot: Option<u32>,
    replay: bool,
    force: bool,
    write: bool,
    allow_backing: bool,
    backup: bool,
    backup_strict: bool,
) -> std::result::Result<fs::FsKind, String> {
    let raw_dev = match format::open_ext_opts(file, fmt, write || replay || force, allow_backing) {
        Ok(d) => d,
        Err(e) if !write && (replay || force) => {
            // Replay/force imply a writable open, which read-only wrappers
            // such as android_sparse reject before super detection. Reopen
            // read-only once so a sparse-wrapped super reports the same
            // super-specific error as a raw one.
            if let Ok(ro) = format::open_ext_opts(file, fmt, false, allow_backing) {
                let is_super = android_super::scan(&ro, None)
                    .map(|p| !p.is_empty())
                    .unwrap_or(false);
                if is_super {
                    return Err("journal replay/force is not supported on Android super logical partitions; open the partition read-only or use a raw extracted image".to_string());
                }
            }
            return Err(e.to_string());
        }
        Err(e) => return Err(e.to_string()),
    };
    // --backup on CLI write commands: a bare --backup creates image.bak the
    // first time and reuses it on later commands (so repeated commands do not
    // fail); --backup-strict preserves the library's refuse-if-exists policy.
    let dev: Arc<dyn qemu_fs::BlockDevice> = if write && backup {
        let bak = format!("{file}.bak");
        if backup_strict {
            if std::path::Path::new(&bak).exists() {
                return Err(format!(
                    "backup file {bak} already exists; move it away or omit --backup-strict"
                ));
            }
            Arc::new(BackupDevice::new(raw_dev, std::path::PathBuf::from(file)))
        } else if std::path::Path::new(&bak).exists() {
            eprintln!(
                "qemu-fs: note: backup {bak} already exists; keeping it (use --backup-strict to refuse instead)"
            );
            raw_dev
        } else {
            Arc::new(BackupDevice::new(raw_dev, std::path::PathBuf::from(file)))
        }
    } else {
        raw_dev
    };
    let opts = qemu_fs::fs::ext::OpenOptions {
        replay_journal: replay,
        force,
    };
    if (lv.is_some()) && (super_part.is_some() || super_slot.is_some()) {
        return Err("--lv cannot be combined with --super-partition/--super-slot".to_string());
    }
    if part.is_some() && (super_part.is_some() || super_slot.is_some()) {
        return Err("--partition cannot be combined with --super-partition/--super-slot".to_string());
    }
    if super_part.is_some() || super_slot.is_some() {
        if replay || force {
            return Err("journal replay/force is not supported on Android super logical partitions".to_string());
        }
        let parts = android_super::scan(&dev, super_slot).map_err(|e| e.to_string())?;
        if parts.is_empty() {
            return Err("image contains no Android super LP metadata".to_string());
        }
        let available = parts
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        if let Some(name) = super_part {
            let sp = parts
                .into_iter()
                .find(|p| p.name == name)
                .ok_or_else(|| format!("super partition '{name}' not found; available: {available}"))?;
            let pdev = sp.device().map_err(|e| e.to_string())?;
            return fs::detect_with(pdev, opts)
                .map_err(|e| format!("super partition {name}: {e}"));
        }
        // --super-slot without --super-partition: pick the single logical
        // partition in that slot that carries a supported filesystem.
        let mut found = Vec::new();
        for sp in &parts {
            if let Ok(pdev) = sp.device() {
                if let Ok(k) = fs::detect_with(pdev, opts) {
                    found.push((sp.name.clone(), k));
                }
            }
        }
        if found.len() == 1 {
            return Ok(found.remove(0).1);
        }
        let slot_desc = match super_slot {
            Some(n) => format!("slot {n}"),
            None => "the selected metadata slot".to_string(),
        };
        if found.len() > 1 {
            let list = found
                .iter()
                .map(|(n, k)| format!("{n}: {}", k.kind()))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(format!(
                "multiple filesystems found in Android super metadata {slot_desc} ({list}); pass --super-partition NAME"
            ));
        }
        return Err(format!(
            "no supported filesystem found in Android super metadata {slot_desc}; partitions: {available}"
        ));
    }
    if let Some(name) = lv {
        if part.is_some() {
            return Err("--partition cannot be combined with --lv".to_string());
        }
        let vols = lvm::scan(&dev).map_err(|e| e.to_string())?;
        let mut matches: Vec<_> = vols
            .into_iter()
            .filter(|v| v.name == name || format!("{}/{}", v.vg, v.name) == name)
            .collect();
        if matches.is_empty() {
            return Err(format!("logical volume {name:?} not found"));
        }
        if matches.len() > 1 {
            return Err(format!("logical volume name {name:?} is ambiguous; use vg/name"));
        }
        let vol = matches.remove(0);
        if !vol.available() {
            return Err(format!(
                "logical volume {}/{} is not readable: {}",
                vol.vg,
                vol.name,
                vol.reason().unwrap_or("unavailable extent mapping")
            ));
        }
        let root = vol.device().map_err(|e| e.to_string())?;
        return fs::detect_with(root, opts).map_err(|e| {
            format!("logical volume {}/{}: {e}", vol.vg, vol.name)
        });
    }
    if let Some(n) = part {
        let parts = partition::parse(&dev);
        match parts.into_iter().find(|p| p.index == n) {
            Some(p) => {
                let root: Arc<dyn qemu_fs::BlockDevice> =
                    Arc::new(SubDevice::new(dev.clone(), p.start, p.length, "partition"));
                return fs::detect_with(root, opts)
                    .map_err(|e| format!("partition {n}: {e}"));
            }
            None => {
                return Err(format!(
                    "partition {n} not found; partitions are numbered from 1 (run: qemu-fs partitions {file})"
                ))
            }
        }
    }
    // Multiple filesystems: never silently pick the first partition.
    let mut found_parts = Vec::new();
    for p in partition::parse(&dev) {
        let sub: Arc<dyn qemu_fs::BlockDevice> =
            Arc::new(SubDevice::new(dev.clone(), p.start, p.length, "partition"));
        if let Ok(f) = fs::detect_with(sub, opts) {
            found_parts.push((p.index, f));
        }
    }
    if found_parts.len() > 1 {
        let list = found_parts
            .iter()
            .map(|(idx, k)| format!("partition {idx}: {}", k.kind()))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "multiple filesystems found ({list}); pass --partition N to choose one explicitly"
        ));
    }
    if let Some((_, f)) = found_parts.pop() {
        return Ok(f);
    }
    if let Ok(f) = fs::detect_with(dev.clone(), opts) {
        return Ok(f);
    }
    let super_parts = android_super::scan(&dev, None).map_err(|e| e.to_string())?;
    if !super_parts.is_empty() {
        if replay || force {
            return Err("journal replay/force is not supported on Android super logical partitions; open the partition read-only or use a raw extracted image".to_string());
        }
        let mut found = Vec::new();
        for sp in super_parts {
            if let Ok(pdev) = sp.device() {
                if let Ok(k) = fs::detect_with(pdev, opts) {
                    found.push((sp.name.clone(), k));
                }
            }
        }
        if found.len() == 1 {
            return Ok(found.remove(0).1);
        }
        if found.len() > 1 {
            let list = found
                .iter()
                .map(|(n, k)| format!("{n}: {}", k.kind()))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(format!(
                "multiple filesystems found in Android super image ({list}); pass --super-partition NAME"
            ));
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

/// Same rendering as [`show_xattr`] but as a JSON string value.
fn xattr_json(value: &[u8]) -> String {
    let mut end = value.len();
    while end > 0 && value[end - 1] == 0 {
        end -= 1;
    }
    let body = &value[..end];
    match std::str::from_utf8(body) {
        Ok(t) if t.chars().all(|c| c.is_ascii_graphic() || c == ' ') => js(t),
        _ => {
            let hex: String = value.iter().map(|b| format!("{b:02x}")).collect();
            js(&format!("0x{hex}"))
        }
    }
}

fn js(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn entry_json(e: &fs::UnifiedEntry) -> String {
    let link = match &e.link_target {
        Some(t) => js(t),
        None => "null".to_string(),
    };
    let nlink = match e.nlink {
        Some(n) => n.to_string(),
        None => "null".to_string(),
    };
    format!(
        "{{\"name\":{},\"path\":{},\"is_dir\":{},\"is_symlink\":{},\"size\":{},\"mode\":{},\"mode_str\":{},\"inode\":{},\"inode64\":{},\"nlink\":{},\"mtime\":{},\"mtime_unix\":{},\"link_target\":{}}}",
        js(&e.name),
        js(&e.path),
        e.is_dir,
        e.is_symlink,
        e.size,
        e.mode,
        js(&format!("{:04o}", e.mode & 0o7777)),
        e.inode,
        e.inode64,
        nlink,
        js(&fmt_ts(e.mtime)),
        e.mtime,
        link
    )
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

fn host_has_xattrs(src: &str) -> Vec<String> {
    #[cfg(unix)]
    {
        use std::ffi::CString;
        let Ok(c) = CString::new(src) else {
            return Vec::new();
        };
        let len = unsafe { libc::listxattr(c.as_ptr(), std::ptr::null_mut(), 0) };
        if len <= 0 {
            return Vec::new();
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
            return Vec::new();
        }
        names.truncate(len as usize);
        return names
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect();
    }
    #[cfg(not(unix))]
    {
        let _ = src;
        Vec::new()
    }
}

#[cfg(unix)]
fn copy_host_xattrs(fsk: &fs::FsKind, src: &str, dest: &str) -> std::result::Result<usize, String> {
    use std::ffi::CString;
    let c = CString::new(src).map_err(|e| e.to_string())?;
    let mut n = 0usize;
    for name in host_has_xattrs(src) {
        let Ok(cname) = CString::new(name.clone()) else {
            continue;
        };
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
        fsk.set_xattr(dest, &name, &val).map_err(|e| e.to_string())?;
        n += 1;
    }
    Ok(n)
}

#[cfg(not(unix))]
fn copy_host_xattrs(_fsk: &fs::FsKind, _src: &str, _dest: &str) -> std::result::Result<usize, String> {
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

/// Epoch seconds as `YYYY-MM-DD HH:MM:SS UTC`, matching the Python CLI.
fn fmt_ts(ts: u64) -> String {
    let secs = ts as i64;
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC",
        y,
        m,
        d,
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Howard Hinnant's days-from-civil, inverted.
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
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn arg_error(msg: &str) -> ExitCode {
    eprintln!("qemu-fs: error: {msg}");
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        return usage();
    }
    // Global options may precede the subcommand, as in the Python CLI.
    let mut prefix: Vec<String> = Vec::new();
    let mut first = 0usize;
    while first < args.len() {
        let a = args[first].as_str();
        match a {
            "--version" | "-V" => {
                println!("qemu-fs {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            "--json" | "--allow-backing" => {
                prefix.push(args[first].clone());
                first += 1;
            }
            "--lv" | "--super-partition" | "--super-slot" | "--format" | "-f" | "--partition" => {
                if first + 1 >= args.len() {
                    return arg_error(&format!("{a} requires a value"));
                }
                if a == "--super-slot" {
                    let v = &args[first + 1];
                    if v.parse::<u32>().is_err() {
                        return arg_error(&format!(
                            "invalid --super-slot value {v:?} (expected a non-negative integer)"
                        ));
                    }
                }
                prefix.push(args[first].clone());
                prefix.push(args[first + 1].clone());
                first += 2;
            }
            _ => break,
        }
    }
    if first >= args.len() {
        return usage();
    }
    let reordered = {
        let cmd = args[first].clone();
        let mut v = Vec::with_capacity(args.len());
        v.push(cmd);
        v.extend(prefix);
        v.extend(args.drain(first + 1..));
        v
    };
    let args = reordered;
    let cmd = args[0].as_str();
    let mut fmt: Option<String> = None;
    let mut part: Option<usize> = None;
    let mut lv_arg: Option<String> = None;
    let mut super_part: Option<String> = None;
    let mut super_slot: Option<u32> = None;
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
    let mut no_xattr_note = false;
    let mut set_xattrs: Vec<String> = Vec::new();
    let mut nul = false;
    let mut hex = false;
    let mut json = false;
    let mut no_follow = false;
    let mut backup = false;
    let mut backup_strict = false;
    let mut parents = false;
    let mut allow_symlinks = false;
    let mut allow_absolute_symlinks = false;
    let mut overwrite = false;
    let mut preserve_meta = true;
    let mut skip_existing = false;
    let mut pos: Vec<String> = Vec::new();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--version" => {
                println!("qemu-fs {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            "--json" => {
                json = true;
                i += 1;
            }
            "--no-follow" => {
                no_follow = true;
                i += 1;
            }
            "--format" | "-f" if i + 1 < args.len() => {
                fmt = Some(args[i + 1].clone());
                i += 2;
            }
            "--partition" if i + 1 < args.len() => {
                let v = &args[i + 1];
                match v.parse::<usize>() {
                    Ok(n) if n > 0 => {
                        part = Some(n);
                        i += 2;
                    }
                    _ => {
                        return arg_error(&format!(
                            "invalid --partition value {v:?} (expected a positive integer)"
                        ))
                    }
                }
            }
            "--lv" if i + 1 < args.len() => {
                lv_arg = Some(args[i + 1].clone());
                i += 2;
            }
            "--super-partition" if i + 1 < args.len() => {
                super_part = Some(args[i + 1].clone());
                i += 2;
            }
            "--super-slot" => {
                let Some(v) = args.get(i + 1) else {
                    return arg_error("--super-slot requires a value");
                };
                match v.parse::<u32>() {
                    Ok(n) => {
                        super_slot = Some(n);
                        i += 2;
                    }
                    Err(_) => {
                        return arg_error(&format!(
                            "invalid --super-slot value {v:?} (expected a non-negative integer)"
                        ))
                    }
                }
            }
            "--format" | "-f" | "--lv" | "--partition" | "--super-partition" => {
                return arg_error(&format!("{} requires a value", args[i]));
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
            "--xattr" if i + 1 < args.len() => {
                set_xattrs.push(args[i + 1].clone());
                i += 2;
            }
            "--preserve-xattr" => {
                preserve_xattr = true;
                i += 1;
            }
            "--no-xattr-note" => {
                no_xattr_note = true;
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
            "--backup-strict" => {
                backup = true;
                backup_strict = true;
                i += 1;
            }
            "-p" | "--parents" => {
                parents = true;
                i += 1;
            }
            "--allow-symlinks" => {
                allow_symlinks = true;
                i += 1;
            }
            "--allow-absolute-symlinks" => {
                allow_symlinks = true;
                allow_absolute_symlinks = true;
                i += 1;
            }
            "--overwrite" => {
                overwrite = true;
                i += 1;
            }
            "--skip-existing" => {
                skip_existing = true;
                i += 1;
            }
            "--no-preserve" => {
                preserve_meta = false;
                i += 1;
            }
            "--depth" => {
                let Some(v) = args.get(i + 1) else {
                    return arg_error("--depth requires a value");
                };
                match v.parse::<usize>() {
                    Ok(n) => {
                        depth = n;
                        i += 2;
                    }
                    Err(_) => {
                        return arg_error(&format!(
                            "invalid --depth value {v:?} (expected an integer 1..32)"
                        ))
                    }
                }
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
    if skip_existing && cmd != "import-tree" {
        return arg_error("--skip-existing is only supported by import-tree");
    }
    if overwrite && !matches!(cmd, "extract" | "import-tree") {
        return arg_error(&format!("--overwrite is not supported by `{cmd}`"));
    }
    if cmd == "import-tree" && overwrite && skip_existing {
        return arg_error("--overwrite and --skip-existing are mutually exclusive");
    }
    if cmd == "walk" && !(1..=32).contains(&depth) {
        return arg_error(&format!("--depth must be between 1 and 32 (got {depth})"));
    }
    if json && !matches!(cmd, "info" | "partitions" | "lvs" | "superls"
        | "probe" | "ls" | "walk" | "fsinfo" | "stat" | "xattr" | "streams")
    {
        return arg_error(&format!(
            "--json is not supported by `{cmd}` (supported: fsinfo, info, ls, lvs, partitions, probe, stat, streams, superls, walk, xattr)"
        ));
    }
    let target = pos[0].clone();
    let rest: Vec<String> = pos[1..].to_vec();

    let result: std::result::Result<(), String> = (|| {
        match cmd {
            "probe" => {
                let (file, _) = split_target(&target);
                let found = format::probe(&file).map_err(|e| e.to_string())?;
                if json {
                    let rows: Vec<String> = found
                        .iter()
                        .map(|r| {
                            format!(
                                "{{\"format\":{},\"confidence\":{}}}",
                                js(r.format),
                                r.confidence
                            )
                        })
                        .collect();
                    println!("[{}]", rows.join(","));
                } else {
                    for r in found {
                        println!("{}\tconfidence={}", r.format, r.confidence);
                    }
                }
            }
            "info" => {
                let (file, _) = split_target(&target);
                let dev = format::open_ext_opts(&file, fmt.as_deref(), false, allow_backing)
                    .map_err(|e| e.to_string())?;
                if json {
                    let details: Vec<String> = dev
                        .describe()
                        .iter()
                        .map(|(k, v)| format!("{}:{}", js(k), js(v)))
                        .collect();
                    println!(
                        "{{\"file\":{},\"format\":{},\"size\":{},\"details\":{{{}}}}}",
                        js(&file),
                        js(dev.format_name()),
                        dev.size(),
                        details.join(",")
                    );
                } else {
                    println!("file:   {file}");
                    println!("format: {}", dev.format_name());
                    println!("size:   {} bytes ({} MiB)", dev.size(), dev.size() / 1048576);
                    for (k, v) in dev.describe() {
                        println!("{:<24} {}", format!("{k}:"), v);
                    }
                }
            }
            "partitions" => {
                let (file, _) = split_target(&target);
                let dev = format::open_ext_opts(&file, fmt.as_deref(), false, allow_backing)
                    .map_err(|e| e.to_string())?;
                let parts = partition::parse(&dev);
                if parts.is_empty() && !json {
                    println!("no partition table found");
                }
                if json {
                    let rows: Vec<String> = parts
                        .iter()
                        .map(|p| {
                            format!(
                                "{{\"index\":{},\"scheme\":{},\"kind\":{},\"start\":{},\"length\":{},\"label\":{},\"uuid\":{}}}",
                                p.index,
                                js(p.scheme),
                                js(&p.kind),
                                p.start,
                                p.length,
                                js(&p.label),
                                js(&p.uuid)
                            )
                        })
                        .collect();
                    println!("[{}]", rows.join(","));
                } else {
                    for p in parts {
                        println!(
                            "{:>2} {:<4} {:<28} start={:<12} len={:<12} {} {}",
                            p.index, p.scheme, p.kind, p.start, p.length, p.label, p.uuid
                        );
                    }
                }
            }
            "lvs" => {
                let (file, _) = split_target(&target);
                let dev = format::open_ext_opts(&file, fmt.as_deref(), false, allow_backing)
                    .map_err(|e| e.to_string())?;
                let vols = lvm::scan(&dev).map_err(|e| e.to_string())?;
                if json {
                    let rows: Vec<String> = vols
                        .iter()
                        .map(|v| {
                            format!(
                                "{{\"vg\":{},\"name\":{},\"uuid\":{},\"size\":{},\"status\":{},\"available\":{},\"reason\":{}}}",
                                js(&v.vg),
                                js(&v.name),
                                js(&v.uuid),
                                v.size,
                                format!(
                                    "[{}]",
                                    v.status.iter().map(|s| js(s)).collect::<Vec<_>>().join(",")
                                ),
                                v.available(),
                                match v.reason() {
                                    Some(r) => js(r),
                                    None => "null".to_string(),
                                }
                            )
                        })
                        .collect();
                    println!("[{}]", rows.join(","));
                } else if vols.is_empty() {
                    println!("no LVM2 logical volumes found");
                } else {
                    for v in &vols {
                        print!(
                            "{}/{} size={} status={}",
                            v.vg,
                            v.name,
                            v.size,
                            v.status.join(",")
                        );
                        match v.reason() {
                            Some(r) => println!(" unavailable ({r})"),
                            None => println!(" ok"),
                        }
                    }
                }
            }
            "superls" => {
                if super_part.is_some() {
                    return Err("--super-partition cannot be used with superls (use --super-slot to choose a metadata slot)".to_string());
                }
                let (file, _) = split_target(&target);
                let dev = format::open_ext_opts(&file, fmt.as_deref(), false, allow_backing)
                    .map_err(|e| e.to_string())?;
                let sps = android_super::scan(&dev, super_slot).map_err(|e| e.to_string())?;
                if json {
                    let rows: Vec<String> = sps
                        .iter()
                        .map(|p| {
                            let fs_name = p.device().ok().and_then(|d| fs::detect(d).ok()).map(|k| k.kind().to_string());
                            format!(
                                "{{\"name\":{},\"group\":{},\"slot\":{},\"attributes\":{},\"size\":{},\"readonly\":{},\"disabled\":{},\"available\":{},\"reason\":{},\"filesystem\":{}}}",
                                js(&p.name),
                                js(&p.group),
                                p.slot,
                                p.attributes,
                                p.size,
                                p.readonly,
                                p.disabled,
                                p.available,
                                match &p.reason { Some(r) => js(r), None => "null".to_string() },
                                match fs_name { Some(f) => js(&f), None => "null".to_string() }
                            )
                        })
                        .collect();
                    println!("[{}]", rows.join(","));
                } else {
                    if sps.is_empty() {
                        println!("no Android super LP metadata found");
                    }
                    for p in &sps {
                        let found_fs = p.device().ok().and_then(|d| fs::detect(d).ok()).map(|k| k.kind().to_string());
                        let mut flags = Vec::new();
                        if p.readonly { flags.push("readonly"); }
                        if p.disabled { flags.push("disabled"); }
                        let fl = if flags.is_empty() { String::new() } else { format!(" [{}]", flags.join(",")) };
                        let fst = found_fs.map(|f| format!(" fs={f}")).unwrap_or_default();
                        match &p.reason {
                            Some(r) => println!("{} group={} slot={} size={}{} unavailable ({}){}", p.name, p.group, p.slot, p.size, fl, r, fst),
                            None => println!("{} group={} slot={} size={}{} ok{}", p.name, p.group, p.slot, p.size, fl, fst),
                        }
                    }
                }
            }
            "ls" | "stat" | "cat" | "walk" | "fsinfo" | "xattr" | "getxattr" | "readlink" | "streams" | "getstream" => {
                let (file, paths) = resolve(&target, &rest);
                if cmd != "fsinfo" && paths.is_empty() {
                    return Err(format!("{cmd} needs a path inside the image"));
                }
                let path = paths.first().cloned().unwrap_or_else(|| "/".to_string());
                let fsk = open_fs(&file, fmt.as_deref(), part, lv_arg.as_deref(), super_part.as_deref(), super_slot, replay, force, false, allow_backing, false, false)?;
                match cmd {
                    "fsinfo" => {
                        if json {
                            let info: Vec<String> = fsk
                                .info()
                                .iter()
                                .map(|(k, v)| format!("{}:{}", js(k), js(v)))
                                .collect();
                            let caps: Vec<String> = fsk
                                .capabilities()
                                .iter()
                                .map(|(k, v)| format!("{}:{}", js(k), v))
                                .collect();
                            println!(
                                "{{\"kind\":{},\"info\":{{{}}},\"capabilities\":{{{}}}}}",
                                js(fsk.kind()),
                                info.join(","),
                                caps.join(",")
                            );
                        } else {
                            println!("kind: {}", fsk.kind());
                            for (k, v) in fsk.info() {
                                println!("{:<24} {}", format!("{k}:"), v);
                            }
                            println!("capabilities:");
                            for (k, v) in fsk.capabilities() {
                                println!("  {k}: {v}");
                            }
                        }
                    }
                    "ls" => {
                        let entries = fsk.list(&path).map_err(|e| e.to_string())?;
                        if json {
                            let rows: Vec<String> = entries.iter().map(entry_json).collect();
                            println!("[{}]", rows.join(","));
                        } else if entries.is_empty() {
                            println!("(empty)");
                        } else {
                            for e in entries {
                                println!(
                                    "{} {:04o} {:>12} {}",
                                    if e.is_dir {
                                        "d"
                                    } else if e.is_symlink {
                                        "l"
                                    } else {
                                        "-"
                                    },
                                    e.mode & 0o7777,
                                    e.size,
                                    e.path
                                );
                            }
                        }
                    }
                    "walk" => {
                        let entries = fsk.walk(&path, depth).map_err(|e| e.to_string())?;
                        let root_depth = path.split('/').filter(|x| !x.is_empty()).count();
                        let truncated = entries.iter().any(|e| {
                            e.is_dir
                                && e.path.split('/').filter(|x| !x.is_empty()).count()
                                    .saturating_sub(root_depth)
                                    >= depth
                                && fsk.list(&e.path).map(|v| !v.is_empty()).unwrap_or(false)
                        });
                        if json {
                            for e in &entries {
                                println!("{}", entry_json(e));
                            }
                        } else {
                            for e in &entries {
                                println!("{}", e.path);
                            }
                        }
                        if truncated {
                            eprintln!(
                                "qemu-fs: note: depth limit {depth} reached; pass --depth N (max 32) to list deeper directories"
                            );
                        }
                    }
                    "stat" => {
                        let e = fsk
                            .stat_follow(&path, !no_follow)
                            .map_err(|x| x.to_string())?;
                        let skipped_xattr = no_follow && e.is_symlink;
                        let supports_xattr = fsk.supports("xattr");
                        let mut names = if supports_xattr && !skipped_xattr {
                            fsk.list_xattr(&path).map_err(|x| x.to_string())?
                        } else {
                            Vec::new()
                        };
                        names.sort();
                        let mut xa = Vec::new();
                        for n in &names {
                            let v = fsk.get_xattr(&path, n).map_err(|x| x.to_string())?;
                            xa.push(format!("{}:{}", js(n), xattr_json(&v)));
                        }
                        if json {
                            let nlink = match e.nlink {
                                Some(n) => n.to_string(),
                                None => "null".to_string(),
                            };
                            let link = match &e.link_target {
                                Some(t) => js(t),
                                None => "null".to_string(),
                            };
                            println!(
                                "{{\"name\":{},\"path\":{},\"is_dir\":{},\"is_symlink\":{},\"size\":{},\"mode\":{},\"mode_str\":{},\"inode\":{},\"inode64\":{},\"nlink\":{},\"mtime\":{},\"mtime_unix\":{},\"link_target\":{},\"xattr_supported\":{},\"xattr_note\":{},\"xattrs\":{{{}}}}}",
                                js(&e.name),
                                js(&e.path),
                                e.is_dir,
                                e.is_symlink,
                                e.size,
                                e.mode,
                                js(&format!("{:04o}", e.mode & 0o7777)),
                                e.inode,
                                e.inode64,
                                nlink,
                                js(&fmt_ts(e.mtime)),
                                e.mtime,
                                link,
                                supports_xattr,
                                if skipped_xattr { js("symlink not followed") } else { "null".to_string() },
                                xa.join(",")
                            );
                        } else {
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
                            println!("inode: {}", e.inode64);
                            match e.nlink {
                                Some(n) => println!("nlink: {n}"),
                                None => println!("nlink: n/a"),
                            }
                            println!("mode:  {:04o}", e.mode & 0o7777);
                            println!("size:  {}", e.size);
                            println!("mtime: {}", fmt_ts(e.mtime));
                            if let Some(t) = e.link_target {
                                println!("link:  -> {t}");
                            }
                            if skipped_xattr {
                                println!("xattr: n/a (symlink not followed; omit --no-follow to read the target)");
                            } else if !supports_xattr {
                                println!("xattr: n/a (filesystem has no extended attributes)");
                            } else if names.is_empty() {
                                println!("xattr: none on this inode");
                            } else {
                                for n in &names {
                                    let v = fsk.get_xattr(&path, n).map_err(|x| x.to_string())?;
                                    show_xattr(n, &v);
                                }
                            }
                        }
                    }
                    "xattr" => {
                        fsk.stat_follow(&path, true).map_err(|e| e.to_string())?;
                        if !fsk.supports("xattr") {
                            if json {
                                println!("{{}}");
                            } else {
                                println!("{path}: filesystem has no extended attributes");
                            }
                            return Ok(());
                        }
                        let names = fsk.list_xattr(&path).map_err(|e| e.to_string())?;
                        if json {
                            let mut xa = Vec::new();
                            for n in &names {
                                let v = fsk.get_xattr(&path, n).map_err(|x| x.to_string())?;
                                xa.push(format!("{}:{}", js(n), xattr_json(&v)));
                            }
                            println!("{{{}}}", xa.join(","));
                        } else if names.is_empty() {
                            println!("{path}: no extended attributes on this inode");
                        } else {
                            for n in names {
                                let v = fsk.get_xattr(&path, &n).map_err(|e| e.to_string())?;
                                show_xattr(&n, &v);
                            }
                        }
                    }
                    "getxattr" => {
                        let name = paths
                            .get(1)
                            .ok_or("getxattr needs an attribute name".to_string())?;
                        let v = fsk.get_xattr(&path, name).map_err(|e| e.to_string())?;
                        use std::io::Write;
                        let mut out = std::io::stdout();
                        out.write_all(&v).map_err(|e| e.to_string())?;
                        // Keep piped output byte exact, but do not glue the value
                        // to the next prompt when a terminal is reading.
                        if std::io::IsTerminal::is_terminal(&out) {
                            let _ = out.write_all(b"\n");
                        }
                    }
                    "streams" => {
                        fsk.stat_follow(&path, true).map_err(|e| e.to_string())?;
                        let st = fsk.streams(&path).map_err(|e| e.to_string())?;
                        if json {
                            let rows: Vec<String> = st
                                .iter()
                                .map(|(n, sz)| format!("{{\"name\":{},\"size\":{}}}", js(n), sz))
                                .collect();
                            println!("[{}]", rows.join(","));
                        } else {
                            for (n, sz) in st {
                                println!("{:<24} {}", if n.is_empty() { "(default)" } else { &n }, sz);
                            }
                        }
                    }
                    "getstream" => {
                        let name = paths
                            .get(1)
                            .ok_or("getstream needs a stream name".to_string())?;
                        let v = fsk.read_stream(&path, name).map_err(|e| e.to_string())?;
                        use std::io::Write;
                        let mut out = std::io::stdout();
                        out.write_all(&v).map_err(|e| e.to_string())?;
                        if std::io::IsTerminal::is_terminal(&out) {
                            let _ = out.write_all(b"\n");
                        }
                    }
                    "readlink" => {
                        println!("{}", fsk.readlink(&path).map_err(|e| e.to_string())?);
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
            "setxattr" | "rmxattr" | "rm" | "mkdir" | "put" | "link" | "rename" | "chmod" | "truncate" | "symlink" | "import-tree"
            | "setstream" | "putstream" | "truncstream" | "rmstream" => {
                let (file, paths) = if cmd == "put" || cmd == "import-tree" {
                    let (f, a, b) = resolve_put(&target, &rest)?;
                    (f, vec![a, b])
                } else if matches!(cmd, "link" | "rename" | "chmod" | "truncate" | "symlink") {
                    let (f, a, b) = resolve_link(&target, &rest)?;
                    (f, vec![a, b])
                } else {
                    resolve(&target, &rest)
                };
                if paths.is_empty() && cmd != "import-tree" {
                    return Err(format!("{cmd} needs a path inside the image"));
                }
                let mut pre_put_file = None;
                if cmd == "put" {
                    let (src, dest_raw) = (&paths[0], &paths[1]);
                    if !dest_raw.starts_with('/') && std::path::Path::new(dest_raw).exists() {
                        return Err(format!(
                            "put: destination {dest_raw:?} is an existing host path; put copies FROM the host INTO the image.\n  usage: qemu-fs put <image> <hostfile> <image-dest>\n     or: qemu-fs put <image>:/<image-dest> <hostfile>"
                        ));
                    }
                    let md = std::fs::metadata(src)
                        .map_err(|e| format!("put: cannot read host file {src:?}: {e}"))?;
                    if md.is_dir() {
                        return Err(format!("put: host source {src:?} is a directory"));
                    }
                    pre_put_file = Some(
                        std::fs::File::open(src)
                            .map_err(|e| format!("put: cannot read host file {src:?}: {e}"))?,
                    );
                }
                if cmd == "import-tree" {
                    let src = &paths[0];
                    let md = std::fs::metadata(src)
                        .map_err(|e| format!("import-tree: cannot read source directory {src:?}: {e}"))?;
                    if !md.is_dir() {
                        return Err(format!("import-tree: source {src:?} is not a directory"));
                    }
                }
                let fsk = open_fs(&file, fmt.as_deref(), part, lv_arg.as_deref(), super_part.as_deref(), super_slot, replay, force, true, allow_backing, backup, backup_strict)?;
                match cmd {
                    "mkdir" => {
                        if parents {
                            fsk.mkdir_all(&paths[0], mode_arg, None)
                                .map_err(|e| e.to_string())?;
                        } else {
                            fsk.mkdir(&paths[0]).map_err(|e| e.to_string())?;
                            if let Some(m) = mode_arg {
                                fsk.set_meta(&paths[0], Some(m), None)
                                    .map_err(|e| e.to_string())?;
                            }
                        }
                        println!("created {}", paths[0]);
                    }
                    "rm" => {
                        if paths[0] == "/" {
                            return Err("refusing to remove /".to_string());
                        }
                        fsk.remove(&paths[0]).map_err(|e| e.to_string())?;
                        println!("removed {}", paths[0]);
                    }
                    "link" => {
                        fsk.link(&paths[0], &paths[1]).map_err(|e| e.to_string())?;
                        println!("linked {} -> {}", paths[0], paths[1]);
                    }
                    "rename" => {
                        fsk.rename(&paths[0], &paths[1]).map_err(|e| e.to_string())?;
                        println!("renamed {} -> {}", paths[0], paths[1]);
                    }
                    "chmod" => {
                        let mode = u16::from_str_radix(paths[1].trim_start_matches("0o"), 8)
                            .map_err(|_| format!("bad octal mode {:?}", paths[1]))?;
                        fsk.chmod(&paths[0], mode).map_err(|e| e.to_string())?;
                        println!("chmod {:04o} {}", mode, paths[0]);
                    }
                    "truncate" => {
                        let size = parse_size(&paths[1])
                            .ok_or_else(|| format!("bad size {:?}", paths[1]))?;
                        fsk.truncate(&paths[0], size).map_err(|e| e.to_string())?;
                        println!("truncated {} to {} bytes", paths[0], size);
                    }
                    "symlink" => {
                        fsk.symlink_with(&paths[0], &paths[1], mode_arg, None)
                            .map_err(|e| e.to_string())?;
                        println!("symlink {} -> {}", paths[0], paths[1]);
                    }
                    "setxattr" => {
                        if paths.len() < 3 {
                            return Err("setxattr needs <path> <name> <value>".to_string());
                        }
                        let (name, text) = (&paths[1], &paths[2]);
                        let mut value = if hex {
                            decode_hex(text)?
                        } else {
                            text.clone().into_bytes()
                        };
                        if nul {
                            value.push(0);
                        }
                        fsk.set_xattr(&paths[0], name, &value)
                            .map_err(|e| e.to_string())?;
                        println!("set {name} on {} ({} bytes)", paths[0], value.len());
                    }
                    "rmxattr" => {
                        let name = paths.get(1).ok_or("rmxattr needs a name".to_string())?;
                        fsk.remove_xattr(&paths[0], name).map_err(|e| e.to_string())?;
                        println!("removed {name} from {}", paths[0]);
                    }
                    "setstream" => {
                        if paths.len() < 3 {
                            return Err("setstream needs <path> <name> <value>".to_string());
                        }
                        let (path, name, text) = (&paths[0], &paths[1], &paths[2]);
                        let value = if hex {
                            decode_hex(text)?
                        } else {
                            let mut v = text.clone().into_bytes();
                            if nul {
                                v.push(0);
                            }
                            v
                        };
                        fsk.write_stream(path, name, &value)
                            .map_err(|e| e.to_string())?;
                        println!("set stream {name} on {path} ({} bytes)", value.len());
                    }
                    "putstream" => {
                        if paths.len() < 3 {
                            return Err("putstream needs <path> <name> <hostfile>".to_string());
                        }
                        let (path, name, src) = (&paths[0], &paths[1], &paths[2]);
                        let data = std::fs::read(src)
                            .map_err(|e| format!("cannot read {src}: {e}"))?;
                        fsk.write_stream(path, name, &data)
                            .map_err(|e| e.to_string())?;
                        println!("wrote {src} to stream {name} on {path} ({} bytes)", data.len());
                    }
                    "truncstream" => {
                        if paths.len() < 3 {
                            return Err("truncstream needs <path> <name> <size>".to_string());
                        }
                        let size = parse_size(&paths[2])
                            .ok_or_else(|| format!("bad size {:?}", paths[2]))?;
                        fsk.truncate_stream(&paths[0], &paths[1], size)
                            .map_err(|e| e.to_string())?;
                        println!("truncated stream {} on {} to {} bytes", paths[1], paths[0], size);
                    }
                    "rmstream" => {
                        if paths.len() < 2 {
                            return Err("rmstream needs <path> <name>".to_string());
                        }
                        fsk.delete_stream(&paths[0], &paths[1])
                            .map_err(|e| e.to_string())?;
                        println!("removed stream {} from {}", paths[1], paths[0]);
                    }
                    "put" => {
                        use std::io::Read as _;
                        let (src, dest_raw) = (&paths[0], &paths[1]);
                        let dest_norm = norm_guest_path(dest_raw);
                        let dest = dest_norm.as_str();
                        let mut srcf = pre_put_file.unwrap();
                        let mut st = fsk.begin_write(dest, None, None).map_err(|e| e.to_string())?;
                        let mut buf = vec![0u8; 1 << 20];
                        loop {
                            let n = match srcf.read(&mut buf) {
                                Ok(n) => n,
                                Err(e) => return Err(format!("cannot read {src}: {e}")),
                            };
                            if n == 0 {
                                break;
                            }
                            st.write(&buf[..n]).map_err(|e| e.to_string())?;
                        }
                        st.finish().map_err(|e| e.to_string())?;
                        if let Some(m) = mode_arg {
                            fsk.set_meta(dest, Some(m), None).map_err(|e| e.to_string())?;
                        }
                        let host = host_has_xattrs(src);
                        if preserve_xattr {
                            copy_host_xattrs(&fsk, src, dest)?;
                        }
                        for item in &set_xattrs {
                            let (name, value) = item
                                .split_once('=')
                                .ok_or("--xattr expects NAME=VALUE".to_string())?;
                            fsk.set_xattr(dest, name, value.as_bytes())
                                .map_err(|e| e.to_string())?;
                        }
                        if !host.is_empty() && !preserve_xattr && set_xattrs.is_empty() && !no_xattr_note
                        {
                            eprintln!(
                                "qemu-fs: note: source has xattr ({}); not copied (pass --preserve-xattr to copy it)",
                                host.join(", ")
                            );
                        }
                        println!("copied host {src} -> image:{dest} (image {file})");
                    }
                    _ => {
                        let (src, dest) = (&paths[0], &paths[1]);
                        let dest_norm = norm_guest_path(dest);
                        let base = if dest_norm == "/" { "" } else { dest_norm.as_str() };
                        let n = fsk
                            .import_tree_to_opts(std::path::Path::new(src), base, overwrite, skip_existing)
                            .map_err(|e| e.to_string())?;
                        println!("imported {n} files/symlinks from {src} into {dest_norm}");
                    }
                }
            }
            "extract" => {
                let (file, embedded) = split_target(&target);
                if embedded.is_some() {
                    return Err("extract writes the whole tree; give <image> <host-dir>".to_string());
                }
                if rest.len() != 1 {
                    return Err("extract needs exactly <image> <host-dir>".to_string());
                }
                let dest = &rest[0];
                let fsk = open_fs(&file, fmt.as_deref(), part, lv_arg.as_deref(), super_part.as_deref(), super_slot, replay, force, false, allow_backing, false, false)?;
                let n = fsk
                    .extract_with(
                        std::path::Path::new(dest),
                        overwrite,
                        allow_symlinks,
                        allow_absolute_symlinks,
                        preserve_meta,
                    )
                    .map_err(|e| e.to_string())?;
                println!("extracted {n} entries to {dest}");
            }
            "mkfs" => {
                if rest.len() < 1 {
                    return Err("mkfs needs <file> <ext4|fat|fat12|fat16|fat32|erofs|iso|iso9660>".to_string());
                }
                let path = &target;
                let fstype = &rest[0];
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
                        return Err(
                            "image has a partition table; pass --force to overwrite".to_string()
                        );
                    }
                    if let Ok(k) = fs::detect(dev.clone()) {
                        return Err(format!(
                            "image already contains {}; pass --force to overwrite",
                            k.kind()
                        ));
                    }
                    let mut head = [0u8; 4096];
                    if dev.read_at(&mut head, 0).is_ok() && head.iter().any(|&b| b != 0) {
                        return Err(
                            "image contains non-zero data; pass --force to overwrite".to_string()
                        );
                    }
                }
                let mut use_backup = backup;
                let bak = format!("{path}.bak");
                if use_backup && std::path::Path::new(&bak).exists() {
                    if backup_strict {
                        return Err(format!(
                            "backup file {bak} already exists; move it away or omit --backup-strict"
                        ));
                    }
                    eprintln!(
                        "qemu-fs: note: backup {bak} already exists; keeping it (use --backup-strict to refuse instead)"
                    );
                    use_backup = false;
                }
                let dev: Arc<dyn qemu_fs::BlockDevice> = if use_backup {
                    Arc::new(BackupDevice::new(dev, std::path::PathBuf::from(path)))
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