// SPDX-License-Identifier: GPL-2.0-or-later
//! Filesystem auto-detection and a uniform view over FAT / ext.

pub mod ext;
pub mod ext_write;
pub mod fat;
pub mod ntfs;

use crate::io::*;
use std::sync::Arc;

pub enum FsKind {
    Fat(fat::Fat),
    Ext(ext::Ext),
    Ntfs(ntfs::Ntfs),
}

#[derive(Clone)]
pub struct UnifiedEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size: u64,
    pub mode: u16,
    pub inode: u32,
    pub mtime: u32,
    pub link_target: Option<String>,
}

fn mbr_fat_ok(b: &[u8]) -> bool {
    if b.len() < 512 || b[510] != 0x55 || b[511] != 0xaa {
        return false;
    }
    let bps = rd_le16(b, 11);
    let spc = b[13];
    [512u16, 1024, 2048, 4096].contains(&bps) && spc.is_power_of_two() && spc > 0
}

pub fn detect(dev: Arc<dyn BlockDevice>) -> Result<FsKind> {
    detect_with(dev, ext::OpenOptions::default())
}

pub fn detect_with(dev: Arc<dyn BlockDevice>, opts: ext::OpenOptions) -> Result<FsKind> {
    // ext family: magic 0xEF53 at offset 1024 + 0x38
    if let Ok(sb) = read_vec(&*dev, 0x438, 2) {
        if rd_le16(&sb, 0) == 0xef53 {
            return Ok(FsKind::Ext(ext::Ext::open_with(dev, opts)?));
        }
    }
    if let Ok(b) = read_vec(&*dev, 0, 512) {
        if &b[3..11] == b"NTFS    " {
            return Ok(FsKind::Ntfs(ntfs::Ntfs::open(dev)?));
        }
    }
    // exFAT is not supported (no exFAT driver)
    if let Ok(h) = read_vec(&*dev, 3, 8) {
        if &h == b"EXFAT   " {
            return Err(Error::new("exFAT is not supported by qemu-fs"));
        }
    }
    if let Ok(b) = read_vec(&*dev, 0, 512) {
        if mbr_fat_ok(&b) {
            return Ok(FsKind::Fat(fat::Fat::open(dev)?));
        }
    }
    Err(Error::new("no supported filesystem found (FAT12/16/32, ext2/3/4)"))
}

impl FsKind {
    pub fn kind(&self) -> &'static str {
        match self {
            FsKind::Fat(f) => match f.fat_bits {
                12 => "fat12",
                16 => "fat16",
                _ => "fat32",
            },
            FsKind::Ext(e) => {
                if e.feature_incompat & 0x40 != 0 || e.feature_incompat & 0x80 != 0 {
                    "ext4"
                } else if e.feature_compat & 0x4 != 0 {
                    "ext3"
                } else {
                    "ext2"
                }
            }
            FsKind::Ntfs(_) => "ntfs",
        }
    }

    pub fn info(&self) -> Vec<(String, String)> {
        match self {
            FsKind::Fat(f) => f.info(),
            FsKind::Ext(e) => e.info(),
            FsKind::Ntfs(n) => n.info(),
        }
    }

    pub fn list(&self, path: &str) -> Result<Vec<UnifiedEntry>> {
        let p = if path.is_empty() { "/" } else { path };
        match self {
            FsKind::Fat(f) => Ok(f
                .list(p)?
                .into_iter()
                .map(|e| UnifiedEntry {
                    name: e.name,
                    path: e.path,
                    is_dir: e.is_dir,
                    is_symlink: false,
                    size: e.size,
                    mode: if e.is_dir { 0o040755 } else { 0o100644 },
                    inode: e.start_cluster,
                    mtime: 0,
                    link_target: None,
                })
                .collect()),
            FsKind::Ext(e) => Ok(e
                .list(p)?
                .into_iter()
                .map(|e| UnifiedEntry {
                    name: e.name,
                    path: e.path,
                    is_dir: e.is_dir,
                    is_symlink: e.is_symlink,
                    size: e.size,
                    mode: e.mode,
                    inode: e.inode,
                    mtime: e.mtime,
                    link_target: e.link_target,
                })
                .collect()),
            FsKind::Ntfs(n) => {
                let base = if p == "/" { String::new() } else { p.trim_end_matches('/').to_string() };
                let mut v = Vec::new();
                for it in n.list(p)? {
                    v.push(UnifiedEntry {
                        path: format!("{base}/{}", it.name),
                        name: it.name,
                        is_dir: it.is_dir,
                        is_symlink: false,
                        size: it.size,
                        mode: if it.is_dir { 0o040755 } else { 0o100644 },
                        inode: it.mft_ref as u32,
                        mtime: 0,
                        link_target: None,
                    });
                }
                Ok(v)
            }
        }
    }

    /// Follow symbolic links segment by segment (max 40 hops).
    /// Resolve symlinks with a real component stack: `.` and `..` are applied
    /// to the stack (so `link -> /b/c` + `..` lands on `/b`, and `..` at the
    /// root is clamped), never as string surgery.
    pub fn resolve(&self, path: &str, follow: bool) -> Result<String> {
        if !follow {
            return Ok(path.to_string());
        }
        const MAX_HOPS: usize = 40;
        const MAX_STEPS: usize = 4096;
        let mut done: Vec<String> = Vec::new();
        let mut pending: Vec<String> = path.split('/').filter(|c| !c.is_empty()).map(String::from).collect();
        let mut hops = 0usize;
        let mut steps = 0usize;
        while !pending.is_empty() {
            steps += 1;
            if steps > MAX_STEPS {
                return Err(Error::new("path has too many components (ELOOP)"));
            }
            let part = pending.remove(0);
            match part.as_str() {
                "." => continue,
                ".." => {
                    done.pop();
                    continue;
                }
                _ => {}
            }
            let mut full = String::new();
            for c in done.iter() {
                full.push('/');
                full.push_str(c);
            }
            full.push('/');
            full.push_str(&part);
            let st = self.stat(&full)?;
            if st.is_symlink {
                hops += 1;
                if hops > MAX_HOPS {
                    return Err(Error::new("too many symbolic links (ELOOP)"));
                }
                let target = st.link_target.unwrap_or_default();
                let mut next: Vec<String> =
                    target.split('/').filter(|c| !c.is_empty()).map(String::from).collect();
                if target.starts_with('/') {
                    done.clear();
                }
                next.extend(pending);
                pending = next;
            } else {
                done.push(part);
            }
        }
        Ok(if done.is_empty() { "/".to_string() } else { format!("/{}", done.join("/")) })
    }

    pub fn readlink(&self, path: &str) -> Result<String> {
        let st = self.stat(path)?;
        if !st.is_symlink {
            return Err(Error::new(format!("{path} is not a symbolic link")));
        }
        Ok(st.link_target.unwrap_or_default())
    }

    pub fn read_file(&self, path: &str) -> Result<Vec<u8>> {
        self.read_file_follow(path, true)
    }

    pub fn read_file_follow(&self, path: &str, follow: bool) -> Result<Vec<u8>> {
        let real = self.resolve(path, follow)?;
        match self {
            FsKind::Fat(f) => f.read_file(&real),
            FsKind::Ext(e) => e.read_file(&real),
            FsKind::Ntfs(n) => n.read_file(&real),
        }
    }

    /// Data streams of a file. NTFS exposes alternate data streams by name;
    /// FAT and ext simply report the single unnamed stream.
    pub fn streams(&self, path: &str) -> Result<Vec<(String, u64)>> {
        let real = self.resolve(path, true)?;
        match self {
            FsKind::Ntfs(n) => n.streams(&real),
            other => {
                let e = other.stat(&real)?;
                Ok(vec![(String::new(), e.size)])
            }
        }
    }

    /// Read one named stream (empty name = the default data stream).
    pub fn read_stream(&self, path: &str, name: &str) -> Result<Vec<u8>> {
        let real = self.resolve(path, true)?;
        match self {
            FsKind::Ntfs(n) => n.read_stream_named(&real, name),
            _ => {
                if name.is_empty() {
                    self.read_file(&real)
                } else {
                    Err(Error::new(format!(
                        "alternate data streams are an NTFS feature; {path} has only the default stream"
                    )))
                }
            }
        }
    }

    /// Target of a symlink / NTFS reparse point.
    pub fn read_link(&self, path: &str) -> Result<Option<String>> {
        match self {
            FsKind::Ntfs(n) => n.read_link(path),
            FsKind::Ext(e) => {
                let ent = e.stat(path)?;
                Ok(ent.link_target.clone())
            }
            // FAT has no symbolic links: reparse points do not exist there
            FsKind::Fat(_) => Ok(None),
        }
    }

    pub fn stat_follow(&self, path: &str, follow: bool) -> Result<UnifiedEntry> {
        let real = self.resolve(path, follow)?;
        self.stat(&real)
    }

    pub fn stat(&self, path: &str) -> Result<UnifiedEntry> {
        match self {
            FsKind::Fat(f) => {
                let e = f.stat(path)?;
                Ok(UnifiedEntry {
                    name: e.name,
                    path: e.path,
                    is_dir: e.is_dir,
                    is_symlink: false,
                    size: e.size,
                    mode: if e.is_dir { 0o040755 } else { 0o100644 },
                    inode: e.start_cluster,
                    mtime: 0,
                    link_target: None,
                })
            }
            FsKind::Ext(e) => {
                let e = e.stat(path)?;
                Ok(UnifiedEntry {
                    name: e.name,
                    path: e.path,
                    is_dir: e.is_dir,
                    is_symlink: e.is_symlink,
                    size: e.size,
                    mode: e.mode,
                    inode: e.inode,
                    mtime: e.mtime,
                    link_target: e.link_target,
                })
            }
            FsKind::Ntfs(n) => {
                let m = n.meta(path, 0)?;
                let name = path.rsplit('/').next().unwrap_or(path).to_string();
                Ok(UnifiedEntry {
                    name,
                    path: path.to_string(),
                    is_dir: m.is_dir,
                    is_symlink: false,
                    size: m.size,
                    mode: if m.is_dir { 0o040755 } else { 0o100644 },
                    inode: m.mft_ref as u32,
                    mtime: m.mtime,
                    link_target: None,
                })
            }
        }
    }

    pub fn writable(&self) -> bool {
        match self {
            FsKind::Fat(f) => f.writable(),
            FsKind::Ext(e) => e.writable(),
            FsKind::Ntfs(n) => n.writable(),
        }
    }

    /// ext counts bytes, FAT/NTFS count UTF-16 code units; both cap at 255.
    fn check_name_len(&self, name: &str) -> Result<()> {
        let (len, unit) = match self {
            FsKind::Ext(_) => (name.len(), "bytes"),
            _ => (name.encode_utf16().count(), "UTF-16 code units"),
        };
        if len > 255 {
            return Err(Error::new(format!(
                "{}: file name is {len} {unit}, the on-disk limit is 255",
                self.kind()
            )));
        }
        if name.is_empty() {
            return Err(Error::new("empty file name"));
        }
        Ok(())
    }

    fn leaf_name(path: &str) -> &str {
        path.trim_end_matches('/').rsplit('/').next().unwrap_or(path)
    }

    /// Create (or overwrite) a regular file with the given contents.
    pub fn create(&self, path: &str, data: &[u8]) -> Result<()> {
        self.check_name_len(Self::leaf_name(path))?;
        let real = self.resolve_parent(path)?;
        match self {
            FsKind::Fat(f) => f.create_file(&real, data),
            FsKind::Ext(e) => e.create_file(&real, data),
            FsKind::Ntfs(n) => n.create_file(&real, data),
        }
    }

    /// Create a directory.
    pub fn mkdir(&self, path: &str) -> Result<()> {
        self.check_name_len(Self::leaf_name(path))?;
        let real = self.resolve_parent(path)?;
        match self {
            FsKind::Fat(f) => f.mkdir(&real),
            FsKind::Ext(e) => e.mkdir(&real),
            FsKind::Ntfs(n) => n.mkdir(&real),
        }
    }

    /// Remove a file or an empty directory.
    pub fn remove(&self, path: &str) -> Result<()> {
        let real = self.resolve_parent(path)?;
        match self {
            FsKind::Fat(f) => f.remove(&real),
            FsKind::Ext(e) => e.remove(&real),
            FsKind::Ntfs(n) => n.remove(&real),
        }
    }

    pub fn write_file(&self, path: &str, data: &[u8]) -> Result<()> {
        self.create(path, data)
    }

    /// Resolve symlinks in the parent only: the last component may not exist.
    fn resolve_parent(&self, path: &str) -> Result<String> {
        let p = path.trim_end_matches('/');
        if p.is_empty() || p == "/" {
            return Err(Error::new("cannot create or remove the root directory"));
        }
        match p.rfind('/') {
            Some(0) | None => Ok(format!("/{}", p.trim_start_matches('/'))),
            Some(i) => {
                let parent = self.resolve(&p[..i], true)?;
                Ok(format!("{}/{}", parent.trim_end_matches('/'), &p[i + 1..]))
            }
        }
    }

    /// Copy a host directory tree into the filesystem.
    pub fn import_tree(&self, src: &std::path::Path) -> Result<usize> {
        fn walk(
            fs: &FsKind,
            dir: &std::path::Path,
            base: &str,
            n: &mut usize,
        ) -> Result<()> {
            for ent in std::fs::read_dir(dir)? {
                let ent = ent?;
                let name = ent.file_name().to_string_lossy().to_string();
                let path = format!("{base}/{name}");
                let md = ent.metadata()?;
                if md.is_dir() {
                    fs.mkdir(&path)?;
                    walk(fs, &ent.path(), &path, n)?;
                } else if md.is_file() {
                    let data = std::fs::read(ent.path())?;
                    fs.create(&path, &data)?;
                    *n += 1;
                }
            }
            Ok(())
        }
        let mut n = 0usize;
        walk(self, src, "", &mut n)?;
        Ok(n)
    }

    /// Copy the whole tree out to a host directory.
    ///
    /// Entry names come from the image, so they are treated as untrusted: a
    /// crafted filesystem can carry a name like `..` or `a/b` and make the
    /// extraction write outside `dest`. Such entries are rejected.
    pub fn extract(&self, dest: &std::path::Path) -> Result<usize> {
        fn safe_name(name: &str) -> bool {
            !name.is_empty()
                && name != "."
                && name != ".."
                && !name.contains(['/', '\\', '\0'])
        }
        fn walk(fs: &FsKind, path: &str, out: &std::path::Path, n: &mut usize) -> Result<()> {
            std::fs::create_dir_all(out)?;
            for e in fs.list(path)? {
                if !safe_name(&e.name) {
                    return Err(Error::new(format!(
                        "extract: refusing unsafe entry name {:?} under {}",
                        e.name, path
                    )));
                }
                let target = out.join(&e.name);
                if e.is_dir {
                    std::fs::create_dir_all(&target)?;
                    walk(fs, &e.path, &target, n)?;
                } else if e.is_symlink {
                    let link = e.link_target.clone().unwrap_or_default();
                    #[cfg(unix)]
                    {
                        let _ = std::fs::remove_file(&target);
                        std::os::unix::fs::symlink(&link, &target)?;
                    }
                    *n += 1;
                } else {
                    let data = fs.read_file(&e.path)?;
                    std::fs::write(&target, &data)?;
                    *n += 1;
                }
            }
            Ok(())
        }
        let mut n = 0usize;
        walk(self, "/", dest, &mut n)?;
        Ok(n)
    }

    /// Recursively list a directory tree (bounded depth).
    pub fn walk(&self, path: &str, depth: usize) -> Result<Vec<UnifiedEntry>> {
        let mut out = self.list(path)?;
        if depth > 1 {
            for e in out.clone() {
                if e.is_dir {
                    let sub = self.walk(&e.path, depth - 1)?;
                    out.extend(sub);
                }
            }
        }
        Ok(out)
    }
}
