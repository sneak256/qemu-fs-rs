// SPDX-License-Identifier: GPL-2.0-or-later
//! Filesystem auto-detection and a uniform view over FAT / ext.

pub mod apfs;
pub mod erofs;
pub mod erofs_write;
pub mod exfat;
pub mod ext;
pub mod ext_write;
pub mod fat;
pub mod iso9660;
pub mod mkfs;
pub mod ntfs;
pub mod squashfs;

use crate::io::*;
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

pub enum FsKind {
    Fat(fat::Fat),
    Ext(ext::Ext),
    Ntfs(ntfs::Ntfs),
    Erofs(erofs::Erofs),
    Iso(iso9660::Iso),
    Squashfs(squashfs::Squashfs),
    Apfs(apfs::Apfs),
    Exfat(exfat::Exfat),
}

/// Internal state of an in-progress streaming write.
pub(crate) enum StreamState {
    Ext(ext_write::ExtStream),
    Fat(fat::FatStream),
    Ntfs(ntfs::NtfsStream),
    Erofs {
        path: String,
        mode: Option<u16>,
        mtime: Option<u32>,
        data: Vec<u8>,
    },
    Iso {
        path: String,
        mode: Option<u16>,
        mtime: Option<u32>,
        data: Vec<u8>,
    },
}

/// Guard for an in-progress streaming write. Feed bounded chunks with
/// [`WriteStream::write`] and commit with [`WriteStream::finish`]; dropping the
/// guard without finishing aborts the write and frees newly allocated blocks.
pub struct WriteStream<'a> {
    fs: &'a FsKind,
    state: Option<StreamState>,
}

impl<'a> WriteStream<'a> {
    pub fn write(&mut self, data: &[u8]) -> Result<()> {
        let st = self
            .state
            .as_mut()
            .ok_or_else(|| Error::new("streaming write: already closed"))?;
        self.fs.write_chunk(st, data)
    }

    pub fn finish(mut self) -> Result<()> {
        let st = self
            .state
            .take()
            .ok_or_else(|| Error::new("streaming write: already closed"))?;
        self.fs.finish_write(st)
    }

    pub fn abort(mut self) {
        if let Some(st) = self.state.take() {
            self.fs.abort_write(st);
        }
    }
}

impl Drop for WriteStream<'_> {
    fn drop(&mut self) {
        if let Some(st) = self.state.take() {
            self.fs.abort_write(st);
        }
    }
}

#[derive(Clone)]
pub struct UnifiedEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size: u64,
    pub mode: u16,
    /// 32-bit view of the filesystem inode number, kept for compatibility;
    /// may collide for inode numbers above 2^32, so never use it as a key.
    pub inode: u32,
    /// Full-width inode number (`inode` is its low 32 bits).  APFS system
    /// volumes in a volume group use 64-bit inode numbers.
    pub inode64: u64,
    pub mtime: u64,
    pub link_target: Option<String>,
    /// Hard link count.  Only ext exposes it; FAT has no hard links and the
    /// NTFS/EROFS/SquashFS parsers do not read the field yet.
    pub nlink: Option<u32>,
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
    // Keep the first real I/O failure: swallowing it turns "backing file not
    // loaded" or "image is corrupt" into the misleading "nothing here".
    let mut probe_err: Option<Error> = None;
    let mut note = |e: Error| {
        if probe_err.is_none() {
            probe_err = Some(e);
        }
    };
    // squashfs: magic "hsqs" at offset 0
    match read_vec(&*dev, 0, 4) {
        Ok(m) if rd_le32(&m, 0) == 0x7371_7368 => {
            return Ok(FsKind::Squashfs(squashfs::Squashfs::open(dev)?));
        }
        Ok(_) => {}
        Err(e) => note(e),
    }
    // erofs: magic 0xE0F5E1E2 at offset 1024
    match read_vec(&*dev, 1024, 4) {
        Ok(m) if rd_le32(&m, 0) == 0xE0F5_E1E2 => {
            return Ok(FsKind::Erofs(erofs::Erofs::open(dev)?));
        }
        Ok(_) => {}
        Err(e) => note(e),
    }
    // apfs: container superblock magic "NXSB" at offset 0x20
    match read_vec(&*dev, 0x20, 4) {
        Ok(m) if rd_le32(&m, 0) == 0x4253_584e => {
            return Ok(FsKind::Apfs(apfs::Apfs::open(dev)?));
        }
        Ok(_) => {}
        Err(e) => note(e),
    }
    // ext family: magic 0xEF53 at offset 1024 + 0x38
    match read_vec(&*dev, 0x438, 2) {
        Ok(sb) if rd_le16(&sb, 0) == 0xef53 => {
            return Ok(FsKind::Ext(ext::Ext::open_with(dev, opts)?));
        }
        Ok(_) => {}
        Err(e) => note(e),
    }
    match read_vec(&*dev, 0, 512) {
        Ok(b) if &b[3..11] == b"NTFS    " => {
            return Ok(FsKind::Ntfs(ntfs::Ntfs::open(dev)?));
        }
        Ok(_) => {}
        Err(e) => note(e),
    }
    match read_vec(&*dev, 3, 8) {
        Ok(h) if &h == b"EXFAT   " => {
            return Ok(FsKind::Exfat(exfat::Exfat::open(dev)?));
        }
        Ok(_) => {}
        Err(e) => note(e),
    }
    // ISO 9660: volume descriptor at sector 16 (offset 32768), "CD001" at +1.
    match read_vec(&*dev, 16 * 2048, 6) {
        Ok(v) if &v[1..6] == b"CD001" => {
            return Ok(FsKind::Iso(iso9660::Iso::open(dev)?));
        }
        Ok(_) => {}
        Err(e) => note(e),
    }
    match read_vec(&*dev, 0, 512) {
        Ok(b) if mbr_fat_ok(&b) => return Ok(FsKind::Fat(fat::Fat::open(dev)?)),
        Ok(_) => {}
        Err(e) => note(e),
    }
    let list = "FAT12/16/32, exFAT, ext2/3/4, NTFS, EROFS, SquashFS, APFS, ISO 9660";
    match probe_err {
        Some(e) => Err(Error::new(format!(
            "no supported filesystem found (probed for {list}); first probe failed: {e}"
        ))),
        None => Err(Error::new(format!(
            "no supported filesystem found (probed for {list})"
        ))),
    }
}


fn extract_safe_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', '\0'])
}

/// Validate a symlink target without touching the host.  Symlink targets are
/// interpreted relative to the directory containing the link, so `parent`
/// carries that directory's components below the extraction root.
fn extract_check_link_target(
    parent: &[String],
    link: &str,
    allow_absolute: bool,
) -> Result<()> {
    if link.is_empty() {
        return Err(Error::new("extract: refusing empty symlink target"));
    }
    if link.contains('\0') || link.contains('\\') {
        return Err(Error::new(format!(
            "extract: refusing unsafe symlink target {:?}",
            link
        )));
    }
    if link.starts_with('/') {
        if !allow_absolute {
            return Err(Error::new(format!(
                "extract: refusing absolute symlink target {:?} (use allow_absolute_symlinks=True in Python or --allow-absolute-symlinks in the CLI to keep it)",
                link
            )));
        }
        // Explicit opt-in: the link is created verbatim. On a host this points
        // outside the extraction root, so it is only appropriate for chroot
        // images where the caller understands the target namespace.
        return Ok(());
    }
    let mut depth = parent.len();
    for part in link.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if depth == 0 {
                    return Err(Error::new(format!(
                        "extract: symlink target {:?} escapes the extraction root",
                        link
                    )));
                }
                depth -= 1;
            }
            _ => depth += 1,
        }
    }
    Ok(())
}

#[cfg(unix)]
struct ExtractDir {
    _file: std::fs::File,
    fd: std::os::fd::RawFd,
}

#[cfg(unix)]
impl ExtractDir {
    fn open_root(dest: &std::path::Path) -> Result<Self> {
        match std::fs::symlink_metadata(dest) {
            Ok(md) => {
                if md.file_type().is_symlink() {
                    return Err(Error::new(format!(
                        "extract: destination {} is a symlink; refusing to follow it",
                        dest.display()
                    )));
                }
                if !md.is_dir() {
                    return Err(Error::new(format!(
                        "extract: destination {} is not a directory",
                        dest.display()
                    )));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir_all(dest).map_err(|e| {
                    Error::new(format!(
                        "extract: cannot create destination {}: {e}",
                        dest.display()
                    ))
                })?;
                let md = std::fs::symlink_metadata(dest)?;
                if md.file_type().is_symlink() || !md.is_dir() {
                    return Err(Error::new(format!(
                        "extract: destination {} is not a real directory",
                        dest.display()
                    )));
                }
            }
            Err(e) => {
                return Err(Error::new(format!(
                    "extract: cannot inspect destination {}: {e}",
                    dest.display()
                )));
            }
        }
        let c = std::ffi::CString::new(dest.as_os_str().as_bytes())
            .map_err(|_| Error::new("extract: destination contains NUL"))?;
        let fd = unsafe {
            libc::open(
                c.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            let e = std::io::Error::last_os_error();
            return Err(Error::new(format!(
                "extract: cannot open destination {} without following symlinks: {e}",
                dest.display()
            )));
        }
        Ok(ExtractDir {
            _file: unsafe { <std::fs::File as std::os::fd::FromRawFd>::from_raw_fd(fd) },
            fd,
        })
    }

    fn open_child(&self, name: &str, path: &std::path::Path) -> Result<Self> {
        let c = extract_cstring(name)?;
        let fd = unsafe {
            libc::openat(
                self.fd,
                c.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            let e = std::io::Error::last_os_error();
            let msg = match e.raw_os_error() {
                Some(libc::ELOOP) => format!(
                    "extract: refusing symlink at {}; symlinks are never followed",
                    path.display()
                ),
                Some(libc::ENOTDIR) => format!(
                    "extract: {} exists and is not a real directory (symlinks are never followed)",
                    path.display()
                ),
                _ => format!("extract: cannot open directory {}: {e}", path.display()),
            };
            return Err(Error::new(msg));
        }
        Ok(ExtractDir {
            _file: unsafe { <std::fs::File as std::os::fd::FromRawFd>::from_raw_fd(fd) },
            fd,
        })
    }

    fn make_child_dir(
        &self,
        name: &str,
        path: &std::path::Path,
        mode: u32,
        mtime: Option<u64>,
    ) -> Result<Self> {
        let c = extract_cstring(name)?;
        let rc = unsafe { libc::mkdirat(self.fd, c.as_ptr(), (mode & 0o777) as libc::mode_t) };
        if rc != 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(Error::new(format!(
                    "extract: cannot create directory {}: {e}",
                    path.display()
                )));
            }
        }
        let child = self.open_child(name, path)?;
        child.apply_meta(mode, mtime)?;
        Ok(child)
    }

    /// Apply mode/mtime through the open directory fd (never through a host
    /// path, so a symlink swap cannot redirect chmod/utimensat).
    fn apply_meta(&self, mode: u32, mtime: Option<u64>) -> Result<()> {
        let rc = unsafe { libc::fchmod(self.fd, (mode & 0o7777) as libc::mode_t) };
        if rc != 0 {
            let e = std::io::Error::last_os_error();
            return Err(Error::new(format!("extract: fchmod failed: {e}")));
        }
        if let Some(t) = mtime {
            let times = [
                libc::timespec { tv_sec: t as libc::time_t, tv_nsec: 0 },
                libc::timespec { tv_sec: t as libc::time_t, tv_nsec: 0 },
            ];
            let rc = unsafe { libc::futimens(self.fd, times.as_ptr()) };
            if rc != 0 {
                let e = std::io::Error::last_os_error();
                return Err(Error::new(format!("extract: futimens failed: {e}")));
            }
        }
        Ok(())
    }

    fn cleanup_error(
        &self,
        name: &std::ffi::CStr,
        path: &std::path::Path,
        action: &str,
        written: usize,
        total: usize,
        err: &dyn std::fmt::Display,
        suffix: &str,
    ) -> Error {
        let rc = unsafe { libc::unlinkat(self.fd, name.as_ptr(), 0) };
        let status = if rc == 0 {
            "partial file removed".to_string()
        } else {
            let e = std::io::Error::last_os_error();
            format!("partial file could not be removed: {e}")
        };
        Error::new(format!(
            "extract: {action} failed for {} after {written} of {total} bytes: {err}; {status}{suffix}",
            path.display()
        ))
    }

    fn create_file<F>(
        &self,
        name: &str,
        path: &std::path::Path,
        total: usize,
        overwrite: bool,
        mode: u32,
        mtime: Option<u64>,
        fill: F,
    ) -> Result<()>
    where
        F: FnOnce(&mut std::fs::File, &mut usize) -> std::io::Result<()>,
    {
        let c = extract_cstring(name)?;
        use std::io::Write as _;
        if !overwrite {
            let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL
                | libc::O_NOFOLLOW | libc::O_CLOEXEC;
            // The temporary creation mode is private; fchmod below sets the
            // final mode before the caller can observe a complete file.
            let fd = unsafe {
                libc::openat(self.fd, c.as_ptr(), flags, 0o600 as libc::mode_t)
            };
            if fd < 0 {
                let e = std::io::Error::last_os_error();
                let msg = match e.raw_os_error() {
                    Some(libc::ELOOP) => format!(
                        "extract: refusing symlink at {}; symlinks are never followed",
                        path.display()
                    ),
                    Some(libc::EEXIST) => format!(
                        "extract: refusing to overwrite existing path {} (a symlink is never followed; use overwrite=True in Python or --overwrite in the CLI for regular files)",
                        path.display()
                    ),
                    _ => format!("extract: cannot create {}: {e}", path.display()),
                };
                return Err(Error::new(msg));
            }
            let mut f = unsafe { <std::fs::File as std::os::fd::FromRawFd>::from_raw_fd(fd) };
            let mut written = 0usize;
            if let Err(e) = fill(&mut f, &mut written) {
                drop(f);
                return Err(self.cleanup_error(
                    c.as_c_str(), path, "write", written, total, &e, "",
                ));
            }
            if let Err(e) = f.flush() {
                drop(f);
                return Err(self.cleanup_error(
                    c.as_c_str(), path, "flush", written, total, &e, "",
                ));
            }
            if unsafe { libc::fchmod(fd, (mode & 0o7777) as libc::mode_t) } != 0 {
                let e = std::io::Error::last_os_error();
                drop(f);
                return Err(self.cleanup_error(
                    c.as_c_str(), path, "fchmod", written, total, &e, "",
                ));
            }
            if let Some(t) = mtime {
                let times = [
                    libc::timespec { tv_sec: t as libc::time_t, tv_nsec: 0 },
                    libc::timespec { tv_sec: t as libc::time_t, tv_nsec: 0 },
                ];
                if unsafe { libc::futimens(fd, times.as_ptr()) } != 0 {
                    let e = std::io::Error::last_os_error();
                    drop(f);
                    return Err(self.cleanup_error(
                        c.as_c_str(), path, "futimens", written, total, &e, "",
                    ));
                }
            }
            return Ok(());
        }

        // overwrite=True: write a private temporary name in the same
        // directory, then rename it over the target only after every byte and
        // metadata write succeeded. A failed overwrite must leave the old
        // target intact, not delete it.
        static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
        let mut tmp_c = None;
        let mut fd = -1;
        for _ in 0..8 {
            let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let tmp_name = format!(".qfs-tmp-{}-{}", std::process::id(), seq);
            let tc = extract_cstring(&tmp_name)?;
            fd = unsafe {
                libc::openat(
                    self.fd, tc.as_ptr(),
                    libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL
                        | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                    0o600 as libc::mode_t,
                )
            };
            if fd >= 0 {
                tmp_c = Some(tc);
                break;
            }
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::EEXIST) {
                return Err(Error::new(format!(
                    "extract: cannot create temporary file for {}: {e}",
                    path.display()
                )));
            }
        }
        if fd < 0 {
            return Err(Error::new(format!(
                "extract: cannot create a unique temporary file for {}",
                path.display()
            )));
        }
        let tmp_c = tmp_c.unwrap();
        let mut f = unsafe { <std::fs::File as std::os::fd::FromRawFd>::from_raw_fd(fd) };
        let mut written = 0usize;
        let fail = |written: usize, e: &dyn std::fmt::Display, action: &str| {
            let err = self.cleanup_error(
                tmp_c.as_c_str(), path, action, written, total, e,
                "; original target left untouched",
            );
            Error::new(err.msg)
        };
        if let Err(e) = fill(&mut f, &mut written) {
            drop(f);
            return Err(fail(written, &e, "write"));
        }
        if let Err(e) = f.flush() {
            drop(f);
            return Err(fail(written, &e, "flush"));
        }
        if unsafe { libc::fchmod(fd, (mode & 0o7777) as libc::mode_t) } != 0 {
            let e = std::io::Error::last_os_error();
            drop(f);
            return Err(fail(written, &e, "fchmod"));
        }
        if let Some(t) = mtime {
            let times = [
                libc::timespec { tv_sec: t as libc::time_t, tv_nsec: 0 },
                libc::timespec { tv_sec: t as libc::time_t, tv_nsec: 0 },
            ];
            if unsafe { libc::futimens(fd, times.as_ptr()) } != 0 {
                let e = std::io::Error::last_os_error();
                drop(f);
                return Err(fail(written, &e, "futimens"));
            }
        }
        if let Err(e) = f.sync_all() {
            drop(f);
            return Err(fail(written, &e, "sync"));
        }
        drop(f);
        if unsafe { libc::renameat(self.fd, tmp_c.as_ptr(), self.fd, c.as_ptr()) } != 0 {
            let e = std::io::Error::last_os_error();
            return Err(self.cleanup_error(
                tmp_c.as_c_str(), path, "rename", written, total, &e,
                "; original target left untouched",
            ));
        }
        Ok(())
    }

    fn create_symlink(
        &self,
        name: &str,
        path: &std::path::Path,
        target: &str,
        overwrite: bool,
    ) -> Result<()> {
        let c = extract_cstring(name)?;
        let t = extract_cstring(target)?;
        if overwrite {
            let rc = unsafe { libc::unlinkat(self.fd, c.as_ptr(), 0) };
            if rc != 0 {
                let e = std::io::Error::last_os_error();
                if e.kind() != std::io::ErrorKind::NotFound {
                    if e.raw_os_error() == Some(libc::EISDIR) {
                        return Err(Error::new(format!(
                            "extract: refusing to replace directory {}",
                            path.display()
                        )));
                    }
                    return Err(Error::new(format!(
                        "extract: cannot replace {}: {e}",
                        path.display()
                    )));
                }
            }
        }
        let rc = unsafe { libc::symlinkat(t.as_ptr(), self.fd, c.as_ptr()) };
        if rc != 0 {
            let e = std::io::Error::last_os_error();
            return Err(Error::new(format!(
                "extract: cannot create symlink {}: {e}",
                path.display()
            )));
        }
        Ok(())
    }
}

#[cfg(unix)]
fn extract_cstring(s: &str) -> Result<std::ffi::CString> {
    std::ffi::CString::new(s)
        .map_err(|_| Error::new(format!("extract: path component contains NUL: {s:?}")))
}

#[cfg(not(unix))]
struct ExtractDir {
    path: std::path::PathBuf,
}

#[cfg(not(unix))]
impl ExtractDir {
    fn open_root(dest: &std::path::Path) -> Result<Self> {
        let md = std::fs::symlink_metadata(dest)?;
        if md.file_type().is_symlink() || !md.is_dir() {
            return Err(Error::new(format!(
                "extract: destination {} is not a real directory",
                dest.display()
            )));
        }
        Ok(ExtractDir { path: dest.to_path_buf() })
    }

    fn child_path(&self, name: &str, path: &std::path::Path) -> Result<ExtractDir> {
        let p = self.path.join(name);
        if let Ok(md) = std::fs::symlink_metadata(&p) {
            if md.file_type().is_symlink() || !md.is_dir() {
                return Err(Error::new(format!(
                    "extract: {} is not a real directory",
                    path.display()
                )));
            }
        }
        Ok(ExtractDir { path: p })
    }

    fn make_child_dir(
        &self,
        name: &str,
        path: &std::path::Path,
        _mode: u32,
        _mtime: Option<u64>,
    ) -> Result<Self> {
        let p = self.path.join(name);
        std::fs::create_dir(&p).or_else(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                Ok(())
            } else {
                Err(e)
            }
        })?;
        self.child_path(name, path)
    }

    fn create_file<F>(
        &self,
        name: &str,
        path: &std::path::Path,
        _total: usize,
        overwrite: bool,
        _mode: u32,
        _mtime: Option<u64>,
        fill: F,
    ) -> Result<()>
    where
        F: FnOnce(&mut std::fs::File, &mut usize) -> std::io::Result<()>,
    {
        let p = self.path.join(name);
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true);
        if overwrite {
            opts.truncate(true);
        } else {
            opts.create_new(true);
        }
        let mut f = opts.open(&p).map_err(|e| {
            Error::new(format!("extract: cannot create {}: {e}", path.display()))
        })?;
        let mut written = 0usize;
        if let Err(e) = fill(&mut f, &mut written) {
            drop(f);
            let _ = std::fs::remove_file(&p);
            return Err(Error::new(format!(
                "extract: write failed for {}: {e}; partial file removed",
                path.display()
            )));
        }
        Ok(())
    }

    fn apply_meta(&self, _mode: u32, _mtime: Option<u64>) -> Result<()> {
        Ok(())
    }

    fn create_symlink(
        &self,
        _name: &str,
        _path: &std::path::Path,
        _target: &str,
        _overwrite: bool,
    ) -> Result<()> {
        Err(Error::new(
            "extract: symlink extraction is only supported on Unix",
        ))
    }
}

/// Check the whole tree before writing anything.  This keeps the default
/// `extract()` from leaving a half-written tree when it hits an existing file,
/// a host symlink, or a disallowed image symlink halfway through.
fn extract_preflight(
    fs: &FsKind,
    path: &str,
    dest: &std::path::Path,
    rel: &[String],
    overwrite: bool,
    allow_symlinks: bool,
    allow_absolute: bool,
    issues: &mut Vec<String>,
    total_bytes: &mut u64,
) -> Result<()> {
    for e in fs.list(path)? {
        if !extract_safe_name(&e.name) {
            issues.push(format!("unsafe entry name {:?} under {}", e.name, path));
            continue;
        }
        let target = dest.join(&e.name);
        let existing = match std::fs::symlink_metadata(&target) {
            Ok(md) => Some(md),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
            Err(err) => {
                issues.push(format!("{}: cannot inspect existing path: {err}", target.display()));
                continue;
            }
        };
        if e.is_symlink {
            if !allow_symlinks {
                issues.push(format!(
                    "{}: image symlink is disabled (use allow_symlinks=True in Python or --allow-symlinks in the CLI)",
                    target.display()
                ));
                continue;
            }
            let link = e.link_target.clone().unwrap_or_default();
            if let Err(err) = extract_check_link_target(rel, &link, allow_absolute) {
                issues.push(format!("{}: {}", target.display(), err));
                continue;
            }
            if let Some(md) = existing {
                if md.is_dir() && !md.file_type().is_symlink() {
                    issues.push(format!(
                        "{}: refusing to replace an existing directory with a symlink",
                        target.display()
                    ));
                } else if !overwrite {
                    issues.push(format!(
                        "{}: existing path (use overwrite=True in Python or --overwrite in the CLI to replace it)",
                        target.display()
                    ));
                }
            }
        } else if e.is_dir {
            if let Some(md) = existing {
                if md.file_type().is_symlink() {
                    issues.push(format!(
                        "{}: refusing symlink at a directory path (symlinks are never followed)",
                        target.display()
                    ));
                    continue;
                }
                if !md.is_dir() {
                    issues.push(format!(
                        "{}: exists and is not a real directory",
                        target.display()
                    ));
                    continue;
                }
            }
            let mut child_rel = rel.to_vec();
            child_rel.push(e.name.clone());
            extract_preflight(
                fs,
                &e.path,
                &target,
                &child_rel,
                overwrite,
                allow_symlinks,
                allow_absolute,
                issues,
                total_bytes,
            )?;
        } else {
            *total_bytes = total_bytes
                .checked_add(e.size)
                .ok_or_else(|| Error::new("extract: tree size overflows u64"))?;
            if let Some(md) = existing {
                if md.is_dir() && !md.file_type().is_symlink() {
                    issues.push(format!(
                        "{}: refusing to replace an existing directory with a file",
                        target.display()
                    ));
                } else if md.file_type().is_symlink() {
                    issues.push(format!(
                        "{}: existing path is a symlink; symlinks are never followed",
                        target.display()
                    ));
                } else if !overwrite {
                    issues.push(format!(
                        "{}: refusing to overwrite an existing file (use overwrite=True in Python or --overwrite in the CLI)",
                        target.display()
                    ));
                }
            }
        }
    }
    Ok(())
}

fn write_all_counted(
    f: &mut std::fs::File,
    data: &[u8],
    written: &mut usize,
) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut off = 0usize;
    while off < data.len() {
        match f.write(&data[off..]) {
            Ok(0) => return Err(std::io::Error::from(std::io::ErrorKind::WriteZero)),
            Ok(n) => {
                off += n;
                *written += n;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(unix)]
fn extract_free_bytes(dest: &std::path::Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let mut probe = dest;
    loop {
        if probe.exists() {
            break;
        }
        probe = probe.parent()?;
    }
    let c = std::ffi::CString::new(probe.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    Some(st.f_bavail as u64 * st.f_frsize as u64)
}

fn extract_walk(
    fs: &FsKind,
    path: &str,
    dir: &ExtractDir,
    out: &std::path::Path,
    rel: &[String],
    n: &mut usize,
    overwrite: bool,
    allow_symlinks: bool,
    allow_absolute: bool,
    preserve: bool,
) -> Result<()> {
    for e in fs.list(path)? {
        if !extract_safe_name(&e.name) {
            return Err(Error::new(format!(
                "extract: refusing unsafe entry name {:?} under {}",
                e.name, path
            )));
        }
        let target = out.join(&e.name);
        if e.is_symlink {
            if !allow_symlinks {
                return Err(Error::new(format!(
                    "extract: refusing symlink {} (use allow_symlinks=True in Python or --allow-symlinks in the CLI to allow safe relative targets)",
                    target.display()
                )));
            }
            let link = e.link_target.clone().unwrap_or_default();
            extract_check_link_target(rel, &link, allow_absolute)?;
            dir.create_symlink(&e.name, &target, &link, overwrite)?;
            *n += 1;
        } else if e.is_dir {
            let mode = if preserve {
                e.mode as u32 & 0o7777
            } else if e.is_dir {
                0o755
            } else {
                0o644
            };
            let mtime = if preserve && e.mtime != 0 { Some(e.mtime) } else { None };
            let child = dir.make_child_dir(&e.name, &target, mode, mtime)?;
            let mut child_rel = rel.to_vec();
            child_rel.push(e.name.clone());
            extract_walk(
                fs,
                &e.path,
                &child,
                &target,
                &child_rel,
                n,
                overwrite,
                allow_symlinks,
                allow_absolute,
                preserve,
            )?;
            // child creation bumps the directory mtime again; restore it last.
            if preserve {
                child.apply_meta(e.mode as u32 & 0o7777,
                                 if e.mtime != 0 { Some(e.mtime) } else { None })?;
            }
        } else {
            let mode = if preserve { e.mode as u32 & 0o7777 } else { 0o644 };
            let mtime = if preserve && e.mtime != 0 { Some(e.mtime) } else { None };
            let total_size = e.size as usize;
            dir.create_file(
                &e.name,
                &target,
                total_size,
                overwrite,
                mode,
                mtime,
                |out, written| {
                    let mut off = 0u64;
                    while off < e.size {
                        let take = ((e.size - off) as usize).min(1 << 20);
                        let chunk = fs
                            .read_range(&e.path, off, take, false)
                            .map_err(|err| {
                                std::io::Error::new(std::io::ErrorKind::Other, err.to_string())
                            })?;
                        if chunk.is_empty() {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::UnexpectedEof,
                                "short read while extracting file",
                            ));
                        }
                        write_all_counted(out, &chunk, written)?;
                        off += chunk.len() as u64;
                    }
                    Ok(())
                },
            )?;
            *n += 1;
        }
    }
    Ok(())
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
            FsKind::Erofs(_) => "erofs",
            FsKind::Iso(_) => "iso9660",
            FsKind::Squashfs(_) => "squashfs",
            FsKind::Apfs(_) => "apfs",
            FsKind::Exfat(_) => "exfat",
        }
    }

    pub fn info(&self) -> Vec<(String, String)> {
        match self {
            FsKind::Fat(f) => f.info(),
            FsKind::Ext(e) => e.info(),
            FsKind::Ntfs(n) => n.info(),
            FsKind::Erofs(e) => e.info(),
            FsKind::Iso(i) => i.info(),
            FsKind::Squashfs(e) => e.info(),
            FsKind::Apfs(a) => a.info(),
            FsKind::Exfat(e) => e.info(),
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
                    inode64: e.start_cluster as u64,
                    mtime: 0,
                    link_target: None,
                    nlink: None,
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
                    inode64: e.inode as u64,
                    mtime: e.mtime as u64,
                    link_target: e.link_target,
                    nlink: Some(e.nlink),
                })
                .collect()),
            FsKind::Ntfs(n) => {
                let base = if p == "/" { String::new() } else { p.trim_end_matches('/').to_string() };
                let mut v = Vec::new();
                for it in n.list(p)? {
                    let m = n.meta_by_ref(it.mft_ref)?;
                    let mode = if m.is_symlink {
                        0o120777
                    } else if m.is_dir {
                        0o040755
                    } else {
                        0o100644
                    };
                    v.push(UnifiedEntry {
                        path: format!("{base}/{}", it.name),
                        name: it.name,
                        is_dir: it.is_dir,
                        is_symlink: m.is_symlink,
                        size: m.size,
                        mode,
                        inode: m.mft_ref as u32,
                        inode64: m.mft_ref,
                        mtime: m.mtime as u64,
                        link_target: m.link_target,
                        nlink: Some(m.nlink),
                    });
                }
                Ok(v)
            }
            FsKind::Erofs(e) => Ok(e
                .list(p)?
                .into_iter()
                .map(|x| UnifiedEntry {
                    path: x.path,
                    name: x.name,
                    is_dir: x.is_dir,
                    is_symlink: x.is_symlink,
                    size: x.size,
                    mode: x.mode,
                    inode: x.inode,
                    inode64: x.inode as u64,
                    mtime: x.mtime,
                    link_target: x.link_target,
                    nlink: None,
                })
                .collect()),
            FsKind::Iso(i) => Ok(i
                .list(p)?
                .into_iter()
                .map(|x| UnifiedEntry {
                    path: x.path,
                    name: x.name,
                    is_dir: x.is_dir,
                    is_symlink: x.is_symlink,
                    size: x.size,
                    mode: x.mode,
                    inode: x.inode,
                    inode64: x.inode as u64,
                    mtime: x.mtime,
                    link_target: x.link_target,
                    nlink: None,
                })
                .collect()),
            FsKind::Squashfs(e) => e.list(p),
            FsKind::Apfs(a) => a.list(p),
            FsKind::Exfat(e) => e.list(p),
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
            let st = self.stat(&full).map_err(|e| {
                if e.msg.contains(path) {
                    e
                } else {
                    Error::new(format!("{path}: {e}"))
                }
            })?;
            if st.is_symlink {
                hops += 1;
                if hops > MAX_HOPS {
                    return Err(Error::new("too many symbolic links (ELOOP)"));
                }
                let mut target = st.link_target.unwrap_or_default();
                if matches!(self, FsKind::Ntfs(_)) {
                    // Windows-created links store backslash-separated targets.
                    target = target.replace('\\', "/");
                    if let Some(rest) = target.strip_prefix("//??/") {
                        target = format!("/{rest}");
                    }
                }
                let mut next: Vec<String> =
                    target.split('/').filter(|c| !c.is_empty()).map(String::from).collect();
                if target.starts_with('/') {
                    // Absolute symlinks inside an APFS volume are relative to
                    // that volume's root, which sits below the synthetic
                    // container root: keep the leading volume component.
                    if matches!(self, FsKind::Apfs(_)) && !done.is_empty() {
                        done.truncate(1);
                    } else {
                        done.clear();
                    }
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

    /// Read at most `length` bytes starting at `offset`. Only the covering
    /// blocks are fetched, so a multi-GB file never lands in memory at once.
    pub fn read_range(&self, path: &str, offset: u64, length: usize, follow: bool) -> Result<Vec<u8>> {
        let real = self.resolve(path, follow)?;
        match self {
            FsKind::Fat(f) => f.read_range(&real, offset, length),
            FsKind::Ext(e) => e.read_range(&real, offset, length),
            FsKind::Ntfs(n) => n.read_range(&real, offset, length),
            FsKind::Erofs(e) => e.read_range(&real, offset, length),
            FsKind::Iso(i) => i.read_range(&real, offset, length),
            FsKind::Squashfs(e) => e.read_range(&real, offset, length),
            FsKind::Apfs(a) => a.read_range(&real, offset, length),
            FsKind::Exfat(e) => e.read_range(&real, offset, length),
        }
    }

    pub fn read_file_follow(&self, path: &str, follow: bool) -> Result<Vec<u8>> {
        let real = self.resolve(path, follow)?;
        match self {
            FsKind::Fat(f) => f.read_file(&real),
            FsKind::Ext(e) => e.read_file(&real),
            FsKind::Ntfs(n) => n.read_file(&real),
            FsKind::Erofs(e) => e.read_file(&real),
            FsKind::Iso(i) => i.read_file(&real),
            FsKind::Squashfs(e) => e.read_file(&real),
            FsKind::Apfs(a) => a.read_file(&real),
            FsKind::Exfat(e) => e.read_file(&real),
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

    /// Write an alternate data stream (empty name = the default stream).
    pub fn write_stream(&self, path: &str, name: &str, data: &[u8]) -> Result<()> {
        if name.is_empty() {
            return self.write_file(path, data);
        }
        match self {
            FsKind::Ntfs(n) => {
                let real = self.resolve(path, true)?;
                n.write_stream(&real, name, data)
            }
            _ => Err(Error::new(format!(
                "alternate data streams are an NTFS feature; {} has only the default stream",
                self.kind()
            ))),
        }
    }

    /// Delete one named alternate data stream.  The default stream cannot be
    /// removed; truncate it to zero instead.
    pub fn delete_stream(&self, path: &str, name: &str) -> Result<()> {
        match self {
            FsKind::Ntfs(n) => {
                let real = self.resolve(path, true)?;
                n.delete_stream(&real, name)
            }
            _ => Err(Error::new(format!(
                "alternate data streams are an NTFS feature; {} has only the default stream",
                self.kind()
            ))),
        }
    }

    /// Truncate or sparsely extend one stream (empty name = the default stream).
    pub fn truncate_stream(&self, path: &str, name: &str, size: u64) -> Result<()> {
        if name.is_empty() {
            return self.truncate(path, size);
        }
        match self {
            FsKind::Ntfs(n) => {
                let real = self.resolve(path, true)?;
                n.truncate_stream(&real, name, size)
            }
            _ => Err(Error::new(format!(
                "alternate data streams are an NTFS feature; {} has only the default stream",
                self.kind()
            ))),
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
            FsKind::Erofs(e) => Ok(e.stat(path)?.link_target.clone()),
            FsKind::Iso(i) => Ok(i.stat(path)?.link_target.clone()),
            FsKind::Squashfs(e) => Ok(e.stat_entry(path)?.link_target.clone()),
            FsKind::Apfs(a) => Ok(a.stat_entry(path)?.link_target.clone()),
            FsKind::Exfat(_) => Ok(None),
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
                    inode64: e.start_cluster as u64,
                    mtime: 0,
                    link_target: None,
                    nlink: None,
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
                    inode64: e.inode as u64,
                    mtime: e.mtime as u64,
                    link_target: e.link_target,
                    nlink: Some(e.nlink),
                })
            }
            FsKind::Ntfs(n) => {
                let m = n.meta(path, 0)?;
                let name = path.rsplit('/').next().unwrap_or(path).to_string();
                let mode = if m.is_symlink {
                    0o120777
                } else if m.is_dir {
                    0o040755
                } else {
                    0o100644
                };
                Ok(UnifiedEntry {
                    name,
                    path: path.to_string(),
                    is_dir: m.is_dir,
                    is_symlink: m.is_symlink,
                    size: m.size,
                    mode,
                    inode: m.mft_ref as u32,
                    inode64: m.mft_ref,
                    mtime: m.mtime as u64,
                    link_target: m.link_target,
                    nlink: Some(m.nlink),
                })
            }
            FsKind::Erofs(e) => {
                let x = e.stat(path)?;
                Ok(UnifiedEntry {
                    name: x.name,
                    path: x.path,
                    is_dir: x.is_dir,
                    is_symlink: x.is_symlink,
                    size: x.size,
                    mode: x.mode,
                    inode: x.inode,
                    inode64: x.inode as u64,
                    mtime: x.mtime,
                    link_target: x.link_target,
                    nlink: None,
                })
            }
            FsKind::Iso(i) => {
                let x = i.stat(path)?;
                Ok(UnifiedEntry {
                    name: x.name,
                    path: x.path,
                    is_dir: x.is_dir,
                    is_symlink: x.is_symlink,
                    size: x.size,
                    mode: x.mode,
                    inode: x.inode,
                    inode64: x.inode as u64,
                    mtime: x.mtime,
                    link_target: x.link_target,
                    nlink: None,
                })
            }
            FsKind::Squashfs(e) => e.stat_entry(path),
            FsKind::Apfs(a) => a.stat_entry(path),
            FsKind::Exfat(e) => e.stat_entry(path),
        }
    }

    pub fn writable(&self) -> bool {
        match self {
            FsKind::Fat(f) => f.writable(),
            FsKind::Ext(e) => e.writable(),
            FsKind::Ntfs(n) => n.writable(),
            FsKind::Erofs(e) => e.is_writable(),
            FsKind::Iso(i) => i.is_writable(),
            FsKind::Squashfs(_) => false,
            FsKind::Apfs(_) => false,
            FsKind::Exfat(_) => false,
        }
    }

    /// Per-operation write support. `writable()` means "the volume is opened
    /// read-write and supports create/overwrite"; this table is the
    /// authoritative answer for scripts that need delete/symlink/chmod.
    pub fn capabilities(&self) -> Vec<(&'static str, bool)> {
        // Format-level support, independent of whether this particular Image
        // was opened writable; `open_writable` reports that separately.
        match self {
            FsKind::Fat(_) => vec![
                ("read", true), ("write", true), ("create", true), ("mkdir", true),
                ("remove", true), ("symlink", false), ("chmod", false),
                ("mtime", false), ("rename", false), ("truncate", false),
                ("xattr", false), ("link", false),
            ],
            FsKind::Ext(_) => vec![
                ("read", true), ("write", true), ("create", true), ("mkdir", true),
                ("remove", true), ("symlink", true), ("chmod", true),
                ("mtime", true), ("rename", true), ("truncate", true),
                ("xattr", true), ("link", true),
            ],
            FsKind::Ntfs(_) => vec![
                ("read", true), ("write", true), ("create", true), ("mkdir", true),
                ("remove", true), ("symlink", true), ("chmod", false),
                ("mtime", true), ("rename", true), ("truncate", true),
                ("xattr", true), ("link", true),
            ],
            FsKind::Erofs(_) => vec![
                ("read", true), ("write", true), ("create", true), ("mkdir", true),
                ("remove", true), ("symlink", true), ("chmod", true),
                ("mtime", true), ("rename", true), ("truncate", true),
                ("xattr", false), ("link", false),
            ],
            FsKind::Iso(_) => vec![
                ("read", true), ("write", true), ("create", true), ("mkdir", true),
                ("remove", true), ("symlink", true), ("chmod", true),
                ("mtime", true), ("rename", true), ("truncate", true),
                ("xattr", false), ("link", false),
            ],
            FsKind::Squashfs(_) => vec![
                ("read", true), ("write", false), ("create", false), ("mkdir", false),
                ("remove", false), ("symlink", false), ("chmod", false),
                ("mtime", false), ("rename", false), ("truncate", false),
                ("xattr", true), ("link", false),
            ],
            FsKind::Apfs(_) => vec![
                ("read", true), ("write", false), ("create", false), ("mkdir", false),
                ("remove", false), ("symlink", false), ("chmod", false),
                ("mtime", false), ("rename", false), ("truncate", false),
                ("xattr", true), ("link", false),
            ],
            FsKind::Exfat(_) => vec![
                ("read", true), ("write", false), ("create", false), ("mkdir", false),
                ("remove", false), ("symlink", false), ("chmod", false),
                ("mtime", false), ("rename", false), ("truncate", false),
                ("xattr", false), ("link", false),
            ],
        }
    }

    pub fn supports(&self, op: &str) -> bool {
        self.capabilities()
            .into_iter()
            .find(|(name, _)| *name == op)
            .map(|(_, ok)| ok)
            .unwrap_or(false)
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
        if name == "." || name == ".." {
            return Err(Error::new(format!(
                "{}: '.' and '..' are reserved names",
                self.kind()
            )));
        }
        Ok(())
    }

    fn leaf_name(path: &str) -> &str {
        path.trim_end_matches('/').rsplit('/').next().unwrap_or(path)
    }

    /// Create (or overwrite) a regular file with the given contents.
    pub fn create(&self, path: &str, data: &[u8]) -> Result<()> {
        self.create_with(path, data, None, None)
    }

    /// Create with optional POSIX mode (0o7777 mask) and mtime (Unix
    /// seconds). FAT and NTFS have no POSIX mode to store; they ignore it.
    pub fn create_with(
        &self,
        path: &str,
        data: &[u8],
        mode: Option<u16>,
        mtime: Option<u32>,
    ) -> Result<()> {
        self.check_name_len(Self::leaf_name(path))?;
        let real = self.resolve_parent(path)?;
        match self {
            FsKind::Fat(f) => f.create_file(&real, data),
            FsKind::Ext(e) => e.create_file_with(&real, data, mode, mtime),
            FsKind::Ntfs(n) => n.create_file_with(&real, data, mtime),
            FsKind::Erofs(e) => e.create_file_with(&real, data, mode, mtime),
            FsKind::Iso(i) => i.create_file_with(&real, data, mode, mtime),
            FsKind::Squashfs(_) | FsKind::Apfs(_) | FsKind::Exfat(_) => Err(Error::new(format!(
                "{}: filesystem is read-only",
                self.kind()
            ))),
        }
    }

    /// Begin a streaming write (create or overwrite a regular file). The
    /// existing file is truncated/created immediately; feed bounded chunks to
    /// [`WriteStream::write`] and commit with [`WriteStream::finish`]. Dropping
    /// the guard without finishing aborts the write and frees newly allocated
    /// blocks while leaving the truncated/empty file in place.
    pub fn begin_write(
        &self,
        path: &str,
        mode: Option<u16>,
        mtime: Option<u32>,
    ) -> Result<WriteStream<'_>> {
        let state = self.begin_write_state(path, mode, mtime)?;
        Ok(WriteStream {
            fs: self,
            state: Some(state),
        })
    }

    pub(crate) fn begin_write_state(
        &self,
        path: &str,
        mode: Option<u16>,
        mtime: Option<u32>,
    ) -> Result<StreamState> {
        self.check_name_len(Self::leaf_name(path))?;
        let real = self.resolve_parent(path)?;
        match self {
            FsKind::Fat(f) => Ok(StreamState::Fat(f.stream_begin(&real)?)),
            FsKind::Ext(e) => Ok(StreamState::Ext(e.stream_begin(&real, mode, mtime)?)),
            FsKind::Ntfs(n) => Ok(StreamState::Ntfs(n.stream_begin(&real, mtime)?)),
            FsKind::Erofs(e) => {
                // EROFS writes are whole-image rebuilds; create the empty file
                // now so abort semantics match ext4/FAT/NTFS, then commit the
                // buffered content on finish().
                e.create_file_with(&real, &[], mode, mtime)?;
                Ok(StreamState::Erofs {
                    path: real,
                    mode,
                    mtime,
                    data: Vec::new(),
                })
            }
            FsKind::Iso(i) => {
                i.create_file_with(&real, &[], mode, mtime)?;
                Ok(StreamState::Iso {
                    path: real,
                    mode,
                    mtime,
                    data: Vec::new(),
                })
            }
            FsKind::Squashfs(_) | FsKind::Apfs(_) | FsKind::Exfat(_) => {
                Err(Error::new(format!(
                    "{}: filesystem is read-only",
                    self.kind()
                )))
            }
        }
    }

    pub(crate) fn write_chunk(&self, st: &mut StreamState, data: &[u8]) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        match (self, st) {
            (FsKind::Ext(e), StreamState::Ext(st)) => e.stream_write(st, data),
            (FsKind::Fat(f), StreamState::Fat(st)) => f.stream_write(st, data),
            (FsKind::Ntfs(n), StreamState::Ntfs(st)) => n.stream_write(st, data),
            (FsKind::Erofs(_), StreamState::Erofs { data: buf, .. }) => {
                buf.try_reserve(data.len())
                    .map_err(|_| Error::new("erofs: out of memory buffering stream"))?;
                buf.extend_from_slice(data);
                Ok(())
            }
            (FsKind::Iso(_), StreamState::Iso { data: buf, .. }) => {
                buf.try_reserve(data.len())
                    .map_err(|_| Error::new("iso9660: out of memory buffering stream"))?;
                buf.extend_from_slice(data);
                Ok(())
            }
            _ => Err(Error::new("streaming write: state does not match filesystem")),
        }
    }

    pub(crate) fn finish_write(&self, st: StreamState) -> Result<()> {
        match (self, st) {
            (FsKind::Ext(e), StreamState::Ext(st)) => e.stream_finish(st),
            (FsKind::Fat(f), StreamState::Fat(st)) => f.stream_finish(st),
            (FsKind::Ntfs(n), StreamState::Ntfs(st)) => n.stream_finish(st),
            (FsKind::Erofs(e), StreamState::Erofs { path, mode, mtime, data }) => {
                e.create_file_with(&path, &data, mode, mtime)
            }
            (FsKind::Iso(i), StreamState::Iso { path, mode, mtime, data }) => {
                i.create_file_with(&path, &data, mode, mtime)
            }
            _ => Err(Error::new("streaming write: state does not match filesystem")),
        }
    }

    pub(crate) fn abort_write(&self, st: StreamState) {
        match (self, st) {
            (FsKind::Ext(e), StreamState::Ext(st)) => e.stream_abort(st),
            (FsKind::Fat(f), StreamState::Fat(st)) => f.stream_abort(st),
            (FsKind::Ntfs(n), StreamState::Ntfs(st)) => n.stream_abort(st),
            (FsKind::Erofs(_), StreamState::Erofs { .. }) => {
                // The empty file was created at begin_write; abort keeps it
                // empty and discards buffered chunks.
            }
            (FsKind::Iso(_), StreamState::Iso { .. }) => {}
            _ => {}
        }
    }

    /// Create a directory.
    pub fn mkdir(&self, path: &str) -> Result<()> {
        self.mkdir_with(path, None, None)
    }

    pub fn mkdir_with(&self, path: &str, mode: Option<u16>, mtime: Option<u32>) -> Result<()> {
        self.check_name_len(Self::leaf_name(path))?;
        let real = self.resolve_parent(path)?;
        match self {
            FsKind::Fat(f) => f.mkdir(&real),
            FsKind::Ext(e) => e.mkdir_with(&real, mode, mtime),
            FsKind::Ntfs(n) => n.mkdir_with(&real, mtime),
            FsKind::Erofs(e) => e.mkdir_with(&real, mode, mtime),
            FsKind::Iso(i) => i.mkdir_with(&real, mode, mtime),
            FsKind::Squashfs(_) | FsKind::Apfs(_) | FsKind::Exfat(_) => Err(Error::new(format!(
                "{}: filesystem is read-only",
                self.kind()
            ))),
        }
    }

    /// Create a directory and any missing parents (`mkdir -p`). Existing
    /// components must be directories; the mode/mtime apply only when the
    /// final directory is newly created.
    pub fn mkdir_all(&self, path: &str, mode: Option<u16>, mtime: Option<u32>) -> Result<()> {
        let p = path.trim_end_matches('/');
        if p.is_empty() || p == "/" {
            return Ok(());
        }
        let mut cur = String::new();
        let mut created_final = false;
        let comps: Vec<&str> = p.split('/').filter(|c| !c.is_empty() && *c != ".").collect();
        if comps.is_empty() {
            return Ok(());
        }
        // Validate the whole path before creating anything, so a rejection can
        // never leave earlier components behind.
        if comps.iter().any(|c| *c == "..") {
            return Err(Error::new(format!("{path}: '..' is not allowed in mkdir -p")));
        }
        for (i, comp) in comps.iter().enumerate() {
            cur.push('/');
            cur.push_str(comp);
            match self.stat_follow(&cur, true) {
                Ok(st) => {
                    if !st.is_dir {
                        return Err(Error::new(format!(
                            "{path}: {cur} exists and is not a directory"
                        )));
                    }
                    if i + 1 == comps.len() {
                        created_final = false;
                    }
                }
                Err(_) => {
                    self.mkdir_with(&cur, None, None)?;
                    if i + 1 == comps.len() {
                        created_final = true;
                    }
                }
            }
        }
        if created_final {
            if mode.is_some() || mtime.is_some() {
                self.set_meta(&cur, mode, mtime)?;
            }
        }
        Ok(())
    }

    /// Set metadata on an existing path. ext stores POSIX mode and mtime;
    /// NTFS stores mtime in $STANDARD_INFORMATION/$FILE_NAME and ignores mode.
    pub fn set_meta(&self, path: &str, mode: Option<u16>, mtime: Option<u32>) -> Result<()> {
        match self {
            FsKind::Ext(e) => e.set_meta(path, mode, mtime),
            FsKind::Ntfs(n) => {
                let real = self.resolve(path, true)?;
                n.set_meta(&real, mtime)
            }
            FsKind::Erofs(e) => e.set_meta(path, mode, mtime),
            FsKind::Iso(i) => i.set_meta(path, mode, mtime),
            FsKind::Fat(_) | FsKind::Squashfs(_) | FsKind::Apfs(_) | FsKind::Exfat(_) => Ok(()),
        }
    }

    /// Create a symbolic link (ext4; NTFS stores a Windows symlink reparse
    /// point). FAT is read/write for files but has no symlink support.
    pub fn symlink_with(
        &self,
        path: &str,
        target: &str,
        mode: Option<u16>,
        mtime: Option<u32>,
    ) -> Result<()> {
        self.check_name_len(Self::leaf_name(path))?;
        let real = self.resolve_parent(path)?;
        match self {
            FsKind::Ext(e) => e.symlink_with(&real, target, mode, mtime),
            FsKind::Fat(_) => Err(Error::new("fat: symbolic links are not supported")),
            FsKind::Ntfs(n) => n.symlink_with(&real, target, mtime),
            FsKind::Erofs(e) => e.symlink_with(&real, target, mode, mtime),
            FsKind::Iso(i) => i.symlink_with(&real, target, mode, mtime),
            FsKind::Squashfs(_) | FsKind::Apfs(_) | FsKind::Exfat(_) => Err(Error::new(format!(
                "{}: filesystem is read-only",
                self.kind()
            ))),
        }
    }

    /// Remove a file or an empty directory.
    pub fn remove(&self, path: &str) -> Result<()> {
        let real = self.resolve_parent(path)?;
        self.check_name_len(Self::leaf_name(path))?;
        match self {
            FsKind::Fat(f) => f.remove(&real),
            FsKind::Ext(e) => e.remove(&real),
            FsKind::Ntfs(n) => n.remove(&real),
            FsKind::Erofs(e) => e.remove(&real),
            FsKind::Iso(i) => i.remove(&real),
            FsKind::Squashfs(_) | FsKind::Apfs(_) | FsKind::Exfat(_) => Err(Error::new(format!(
                "{}: filesystem is read-only",
                self.kind()
            ))),
        }
    }

    /// Rename/move a file or directory (POSIX overwrite semantics where the
    /// underlying filesystem supports it).
    pub fn rename(&self, src: &str, dst: &str) -> Result<()> {
        if src.trim_end_matches('/').is_empty() || dst.trim_end_matches('/').is_empty() {
            return Err(Error::new("cannot rename the root directory"));
        }
        self.check_name_len(Self::leaf_name(src))?;
        self.check_name_len(Self::leaf_name(dst))?;
        let sp = self.resolve_parent(src)
            .map_err(|e| Error::new(format!("rename source {src}: {e}")))?;
        let dp = self.resolve_parent(dst)
            .map_err(|e| Error::new(format!("rename destination {dst}: {e}")))?;
        match self {
            FsKind::Ext(e) => e.rename(&sp, &dp),
            FsKind::Ntfs(n) => n.rename(&sp, &dp),
            FsKind::Fat(_) => Err(Error::new("fat: rename is not supported")),
            FsKind::Erofs(e) => e.rename(&sp, &dp),
            FsKind::Iso(i) => i.rename(&sp, &dp),
            FsKind::Squashfs(_) | FsKind::Apfs(_) | FsKind::Exfat(_) => Err(Error::new(format!(
                "{}: filesystem is read-only",
                self.kind()
            ))),
        }.map_err(|e| Error::new(format!("rename {src} -> {dst}: {e}")))
    }

    /// Change POSIX permission bits (only ext persists them).
    pub fn chmod(&self, path: &str, mode: u16) -> Result<()> {
        match self {
            FsKind::Ext(e) => e.set_meta(path, Some(mode), None),
            FsKind::Fat(_) | FsKind::Ntfs(_) => Ok(()),
            FsKind::Erofs(e) => e.set_meta(path, Some(mode), None),
            FsKind::Iso(i) => i.set_meta(path, Some(mode), None),
            FsKind::Squashfs(_) | FsKind::Apfs(_) | FsKind::Exfat(_) => Err(Error::new(format!(
                "{}: filesystem is read-only",
                self.kind()
            ))),
        }
    }

    /// Truncate or sparsely extend a regular file (ext4 and NTFS).
    pub fn truncate(&self, path: &str, size: u64) -> Result<()> {
        match self {
            FsKind::Ext(e) => e.truncate(path, size),
            FsKind::Fat(_) => Err(Error::new("fat: truncate is not supported")),
            FsKind::Ntfs(n) => {
                let real = self.resolve(path, true)?;
                n.truncate(&real, size)
            }
            FsKind::Erofs(e) => e.truncate(path, size),
            FsKind::Iso(i) => i.truncate(path, size),
            FsKind::Squashfs(_) | FsKind::Apfs(_) | FsKind::Exfat(_) => Err(Error::new(format!(
                "{}: filesystem is read-only",
                self.kind()
            ))),
        }
    }

    /// Create or overwrite a regular file with the given contents.
    pub fn write_file(&self, path: &str, data: &[u8]) -> Result<()> {
        self.create(path, data)
    }

    /// Extended attributes: ext2/3/4 xattr blocks, NTFS EAs (resident or
    /// non-resident `$EA`), APFS/SquashFS xattrs. FAT/exFAT have none; other read-only formats
    /// reject writes.
    pub fn list_xattr(&self, path: &str) -> Result<Vec<String>> {
        match self {
            FsKind::Ext(e) => e.list_xattr(&self.resolve(path, true)?),
            FsKind::Ntfs(n) => {
                let real = self.resolve(path, true)?;
                n.list_xattr(&real)
            }
            FsKind::Apfs(a) => a.list_xattr(path),
            FsKind::Squashfs(e) => e.list_xattr(path),
            _ => Err(Error::new(format!(
                "xattr: {} has no extended attributes (ext2/3/4, NTFS, APFS and SquashFS only)",
                self.kind()
            ))),
        }
    }

    pub fn get_xattr(&self, path: &str, name: &str) -> Result<Vec<u8>> {
        match self {
            FsKind::Ext(e) => e.get_xattr(&self.resolve(path, true)?, name),
            FsKind::Ntfs(n) => {
                let real = self.resolve(path, true)?;
                n.get_xattr(&real, name)
            }
            FsKind::Apfs(a) => a.get_xattr(path, name),
            FsKind::Squashfs(e) => e.get_xattr(path, name),
            _ => Err(Error::new(format!(
                "xattr: {} has no extended attributes (ext2/3/4, NTFS, APFS and SquashFS only)",
                self.kind()
            ))),
        }
    }

    pub fn set_xattr(&self, path: &str, name: &str, value: &[u8]) -> Result<()> {
        match self {
            FsKind::Ext(e) => e.set_xattr(&self.resolve(path, true)?, name, value),
            FsKind::Ntfs(n) => {
                let real = self.resolve(path, true)?;
                n.set_xattr(&real, name, value)
            }
            FsKind::Fat(_) => Err(Error::new(
                "xattr: fat has no extended attributes (ext2/3/4, NTFS, APFS and SquashFS only)",
            )),
            FsKind::Apfs(_) | FsKind::Squashfs(_) | FsKind::Exfat(_) => Err(Error::new(format!(
                "{}: filesystem is read-only",
                self.kind()
            ))),
            _ => Err(Error::new(format!(
                "xattr: {} has no extended attributes (ext2/3/4, NTFS, APFS and SquashFS only)",
                self.kind()
            ))),
        }
    }

    pub fn remove_xattr(&self, path: &str, name: &str) -> Result<()> {
        match self {
            FsKind::Ext(e) => e.remove_xattr(&self.resolve(path, true)?, name),
            FsKind::Ntfs(n) => {
                let real = self.resolve(path, true)?;
                n.remove_xattr(&real, name)
            }
            FsKind::Fat(_) => Err(Error::new(
                "xattr: fat has no extended attributes (ext2/3/4, NTFS, APFS and SquashFS only)",
            )),
            FsKind::Apfs(_) | FsKind::Squashfs(_) | FsKind::Exfat(_) => Err(Error::new(format!(
                "{}: filesystem is read-only",
                self.kind()
            ))),
            _ => Err(Error::new(format!(
                "xattr: {} has no extended attributes (ext2/3/4, NTFS, APFS and SquashFS only)",
                self.kind()
            ))),
        }
    }

    /// Create a hard link (ext4 and NTFS; NTFS adds a FILE_NAME attribute and
    /// bumps the record link count).
    pub fn link(&self, src: &str, dst: &str) -> Result<()> {
        if src.trim_end_matches('/').is_empty() || dst.trim_end_matches('/').is_empty() {
            return Err(Error::new("cannot link the root directory"));
        }
        self.check_name_len(Self::leaf_name(src))?;
        self.check_name_len(Self::leaf_name(dst))?;
        let src_real = self.resolve_parent(src)
            .map_err(|e| Error::new(format!("link source {src}: {e}")))?;
        let dst_real = self.resolve_parent(dst)
            .map_err(|e| Error::new(format!("link destination {dst}: {e}")))?;
        match self {
            FsKind::Ext(e) => e.link(&src_real, &dst_real),
            FsKind::Ntfs(n) => n.link(&src_real, &dst_real),
            FsKind::Apfs(_) => Err(Error::new("apfs: filesystem is read-only")),
            _ => Err(Error::new(format!(
                "link: hard links are not supported on {}",
                self.kind()
            ))),
        }.map_err(|e| Error::new(format!("link {src} -> {dst}: {e}")))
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
                let parent = self.resolve(&p[..i], true)
                    .map_err(|e| Error::new(format!("{path}: {e}")))?;
                let st = self.stat(&parent)
                    .map_err(|e| Error::new(format!("{path}: {e}")))?;
                if !st.is_dir {
                    return Err(Error::new(format!(
                        "{path}: parent {parent} is not a directory"
                    )));
                }
                Ok(format!("{}/{}", parent.trim_end_matches('/'), &p[i + 1..]))
            }
        }
    }

    /// Copy a host directory tree into the filesystem, including symbolic
    /// links. Directory and root metadata are applied after their contents so
    /// creating children cannot overwrite the source timestamps.
    pub fn import_tree(&self, src: &std::path::Path) -> Result<usize> {
        self.import_tree_to_opts(src, "", false, false)
    }

    /// Same as [`Self::import_tree`] but places the tree under `base`
    /// (`""` is the image root).  The root inode metadata of the image is only
    /// applied when importing into the root.
    pub fn import_tree_to(&self, src: &std::path::Path, base: &str) -> Result<usize> {
        self.import_tree_to_opts(src, base, false, false)
    }

    /// Import a host tree with explicit conflict policy: `overwrite` merges
    /// existing directories and replaces existing files/symlinks;
    /// `skip_existing` merges directories and keeps existing files/symlinks.
    /// The default (both false) refuses any pre-existing destination entry.
    /// All conflicts and host-side prerequisites are checked before the first
    /// write.
    pub fn import_tree_to_opts(
        &self,
        src: &std::path::Path,
        base: &str,
        overwrite: bool,
        skip_existing: bool,
    ) -> Result<usize> {
        if overwrite && skip_existing {
            return Err(Error::new(
                "import-tree: --overwrite and --skip-existing are mutually exclusive",
            ));
        }
        fn meta(md: &std::fs::Metadata) -> (Option<u16>, Option<u32>) {
            #[cfg(unix)]
            let mode = {
                use std::os::unix::fs::PermissionsExt;
                Some((md.permissions().mode() & 0o7777) as u16)
            };
            #[cfg(not(unix))]
            let mode = None;
            let mtime = md
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as u32);
            (mode, mtime)
        }
        // Resolve an existing destination prefix through guest symlinks and
        // reject `..`; returns a canonical guest path ("" means the root).  A
        // missing suffix is kept lexically because no symlink can exist below
        // a missing component.
        fn normalize_base(fs: &FsKind, base: &str) -> Result<String> {
            let mut raw = base.trim_end_matches('/').to_string();
            if raw.is_empty() || raw == "/" {
                return Ok(String::new());
            }
            if !raw.starts_with('/') {
                raw.insert(0, '/');
            }
            let comps: Vec<&str> = raw
                .split('/')
                .filter(|c| !c.is_empty() && *c != ".")
                .collect();
            if comps.iter().any(|c| *c == "..") {
                return Err(Error::new(format!(
                    "import-tree: destination {base:?} must not contain '..'"
                )));
            }
            let mut resolved = String::new();
            for (i, comp) in comps.iter().enumerate() {
                let cand = format!("{resolved}/{comp}");
                match fs.stat_follow(&cand, false) {
                    Ok(st) => {
                        if st.is_symlink {
                            let target = fs.resolve(&cand, true).map_err(|e| {
                                Error::new(format!(
                                    "import-tree: destination {base:?}: cannot resolve symlink {cand}: {e}"
                                ))
                            })?;
                            resolved = target.trim_end_matches('/').to_string();
                        } else {
                            if i + 1 < comps.len() && !st.is_dir {
                                return Err(Error::new(format!(
                                    "import-tree: destination {cand} is not a directory"
                                )));
                            }
                            resolved = cand;
                        }
                    }
                    Err(_) => {
                        for rest in &comps[i..] {
                            resolved.push('/');
                            resolved.push_str(rest);
                        }
                        break;
                    }
                }
            }
            Ok(resolved)
        }
        // An existing directory may only be replaced by a file/symlink when
        // it is empty; otherwise tell the user how to unblock the conflict.
        fn ensure_replaceable_dir(fs: &FsKind, path: &str, kind: &str) -> Result<()> {
            let entries = fs.list(path).map_err(|e| {
                Error::new(format!("import-tree: {path}: cannot inspect directory: {e}"))
            })?;
            if !entries.is_empty() {
                return Err(Error::new(format!(
                    "import-tree: cannot replace non-empty directory {path} with {kind}; remove its children first"
                )));
            }
            Ok(())
        }
        fn preflight(
            fs: &FsKind,
            dir: &std::path::Path,
            base: &str,
            overwrite: bool,
            skip_existing: bool,
        ) -> Result<()> {
            let entries = std::fs::read_dir(dir).map_err(|e| {
                Error::new(format!(
                    "import-tree: cannot read source directory {}: {e}",
                    dir.display()
                ))
            })?;
            for ent in entries {
                let ent = ent?;
                let name = ent.file_name().to_string_lossy().to_string();
                let path = format!("{base}/{name}");
                let md = std::fs::symlink_metadata(ent.path())?;
                let is_symlink = md.file_type().is_symlink();
                // Mirror walk(): sockets/FIFOs/devices are ignored.
                if !md.is_dir() && !md.is_file() && !is_symlink {
                    continue;
                }
                fs.check_name_len(&name)
                    .map_err(|e| Error::new(format!("import-tree: {path}: {e}")))?;
                if is_symlink {
                    if !fs.supports("symlink") {
                        return Err(Error::new(format!(
                            "import-tree: {path}: symbolic links are not supported on {}",
                            fs.kind()
                        )));
                    }
                    std::fs::read_link(ent.path()).map_err(|e| {
                        Error::new(format!(
                            "import-tree: cannot read host symlink {}: {e}",
                            ent.path().display()
                        ))
                    })?;
                } else if md.is_file() {
                    std::fs::File::open(ent.path()).map_err(|e| {
                        Error::new(format!(
                            "import-tree: cannot read host file {}: {e}",
                            ent.path().display()
                        ))
                    })?;
                }
                let existing = fs.stat_follow(&path, false).ok();
                if md.is_dir() {
                    if let Some(de) = existing {
                        if de.is_dir {
                            if !overwrite && !skip_existing {
                                return Err(Error::new(format!(
                                    "import-tree: {path} already exists; use --overwrite to merge or --skip-existing to keep existing entries"
                                )));
                            }
                        } else if skip_existing {
                            continue;
                        } else if !overwrite {
                            return Err(Error::new(format!(
                                "import-tree: {path} already exists and is not a directory; use --overwrite to replace it"
                            )));
                        }
                    }
                    // Validate the host subtree even when the destination
                    // directory does not exist yet.
                    preflight(fs, &ent.path(), &path, overwrite, skip_existing)?;
                } else if is_symlink {
                    if let Some(de) = existing {
                        if skip_existing {
                            continue;
                        }
                        if de.is_dir {
                            if !overwrite {
                                return Err(Error::new(format!(
                                    "import-tree: cannot replace directory {path} with a symlink (use --skip-existing to keep it; --overwrite only replaces an empty directory)"
                                )));
                            }
                            ensure_replaceable_dir(fs, &path, "a symlink")?;
                        } else if !overwrite {
                            return Err(Error::new(format!(
                                "import-tree: {path} already exists; use --overwrite to replace it or --skip-existing to keep it"
                            )));
                        }
                    }
                } else if md.is_file() {
                    if let Some(de) = existing {
                        if skip_existing {
                            continue;
                        }
                        if de.is_dir {
                            if !overwrite {
                                return Err(Error::new(format!(
                                    "import-tree: cannot replace directory {path} with a file (use --skip-existing to keep it; --overwrite only replaces an empty directory)"
                                )));
                            }
                            ensure_replaceable_dir(fs, &path, "a file")?;
                        } else if !overwrite {
                            return Err(Error::new(format!(
                                "import-tree: {path} already exists; use --overwrite to replace it or --skip-existing to keep it"
                            )));
                        }
                    }
                }
            }
            Ok(())
        }
        fn walk(
            fs: &FsKind,
            dir: &std::path::Path,
            base: &str,
            n: &mut usize,
            overwrite: bool,
            skip_existing: bool,
        ) -> Result<()> {
            for ent in std::fs::read_dir(dir)? {
                let ent = ent?;
                let name = ent.file_name().to_string_lossy().to_string();
                let path = format!("{base}/{name}");
                // symlink_metadata: never follow a host symlink, its own mode
                // and mtime are what belongs in the image.
                let md = std::fs::symlink_metadata(ent.path())?;
                let (mode, mtime) = meta(&md);
                if md.file_type().is_symlink() {
                    let mut has_existing = false;
                    if let Ok(de) = fs.stat_follow(&path, false) {
                        if skip_existing {
                            continue;
                        }
                        if de.is_dir {
                            if !overwrite {
                                return Err(Error::new(format!(
                                    "import-tree: cannot replace directory {path} with a symlink (use --skip-existing to keep it; --overwrite only replaces an empty directory)"
                                )));
                            }
                            ensure_replaceable_dir(fs, &path, "a symlink")?;
                        } else if !overwrite {
                            return Err(Error::new(format!(
                                "import-tree: {path} already exists; use --overwrite to replace it or --skip-existing to keep it"
                            )));
                        }
                        has_existing = true;
                    }
                    let target = std::fs::read_link(ent.path())?;
                    if !fs.supports("symlink") {
                        return Err(Error::new(format!(
                            "import-tree: {path}: symbolic links are not supported on {}",
                            fs.kind()
                        )));
                    }
                    if has_existing {
                        fs.remove(&path)?;
                    }
                    fs.symlink_with(&path, &target.to_string_lossy(), mode, mtime)?;
                    *n += 1;
                } else if md.is_dir() {
                    let mut preexisting_dir = false;
                    if let Ok(de) = fs.stat_follow(&path, false) {
                        if de.is_dir {
                            preexisting_dir = true;
                            if !overwrite && !skip_existing {
                                return Err(Error::new(format!(
                                    "import-tree: {path} already exists; use --overwrite to merge or --skip-existing to keep existing entries"
                                )));
                            }
                        } else if skip_existing {
                            continue;
                        } else if overwrite {
                            fs.remove(&path)?;
                            fs.mkdir_with(&path, mode, mtime)?;
                        } else {
                            return Err(Error::new(format!(
                                "import-tree: {path} already exists and is not a directory; use --overwrite to replace it"
                            )));
                        }
                    } else {
                        fs.mkdir_with(&path, mode, mtime)?;
                    }
                    walk(fs, &ent.path(), &path, n, overwrite, skip_existing)?;
                    // Only newly created directories take the source metadata;
                    // merging into an existing directory leaves its mode/times
                    // alone (same for --skip-existing and --overwrite).
                    if !preexisting_dir {
                        fs.set_meta(&path, mode, mtime)?;
                    }
                } else if md.is_file() {
                    let mut remove_symlink = false;
                    if let Ok(de) = fs.stat_follow(&path, false) {
                        if skip_existing {
                            continue;
                        }
                        if de.is_dir {
                            if !overwrite {
                                return Err(Error::new(format!(
                                    "import-tree: cannot replace directory {path} with a file (use --skip-existing to keep it; --overwrite only replaces an empty directory)"
                                )));
                            }
                            ensure_replaceable_dir(fs, &path, "a file")?;
                        } else if !overwrite {
                            return Err(Error::new(format!(
                                "import-tree: {path} already exists; use --overwrite to replace it or --skip-existing to keep it"
                            )));
                        }
                        remove_symlink = de.is_symlink || de.is_dir;
                    }
                    use std::io::Read as _;
                    let mut srcf = std::fs::File::open(ent.path())?;
                    if remove_symlink {
                        fs.remove(&path)?;
                    }
                    let mut st = fs.begin_write(&path, mode, mtime)?;
                    let mut buf = vec![0u8; 1 << 20];
                    loop {
                        let got = srcf.read(&mut buf)?;
                        if got == 0 {
                            break;
                        }
                        st.write(&buf[..got])?;
                    }
                    st.finish()?;
                    *n += 1;
                }
            }
            Ok(())
        }
        // Validate the host source before touching the image: a failed
        // request must not leave a newly created destination behind.
        let root_md = std::fs::metadata(src).map_err(|e| {
            Error::new(format!(
                "import-tree: cannot read source directory {}: {e}",
                src.display()
            ))
        })?;
        if !root_md.is_dir() {
            return Err(Error::new(format!(
                "import-tree: source {} is not a directory",
                src.display()
            )));
        }
        let base = normalize_base(self, base)?;
        let base_preexisting = if base.is_empty() {
            true
        } else {
            match self.stat_follow(&base, true) {
                Ok(st) => {
                    if !st.is_dir {
                        return Err(Error::new(format!(
                            "import-tree: destination {base} exists and is not a directory"
                        )));
                    }
                    true
                }
                Err(_) => false,
            }
        };
        // Check every conflict and host-side prerequisite up front so a
        // rejected import leaves the image unchanged.
        preflight(self, src, &base, overwrite, skip_existing)?;
        if !base.is_empty() && !base_preexisting {
            self.mkdir_all(&base, None, None)?;
        }
        let mut n = 0usize;
        walk(self, src, &base, &mut n, overwrite, skip_existing)?;
        let (mode, mtime) = meta(&root_md);
        if !(base_preexisting && (skip_existing || overwrite)) {
            if base.is_empty() {
                self.set_meta("/", mode, mtime)?;
            } else {
                self.set_meta(&base, mode, mtime)?;
            }
        }
        Ok(n)
    }

    /// Copy the whole tree out to a host directory.
    ///
    /// Entry names come from the image, so they are treated as untrusted:
    /// names like `..` or `a/b` are rejected.  The host side is untrusted
    /// too: extraction never follows a pre-existing symlink, refuses to
    /// overwrite files unless the caller explicitly opts in, and rejects
    /// image symlinks by default.
    pub fn extract(&self, dest: &std::path::Path) -> Result<usize> {
        self.extract_with(dest, false, false, false, true)
    }

    /// Extract with explicit host-side policy.
    ///
    /// `overwrite` permits replacing an existing regular file (never a
    /// symlink or directory).  `allow_symlinks` permits image symlinks whose
    /// target is relative and, after lexical normalization, stays inside the
    /// extraction root.  `allow_absolute_symlinks` additionally keeps
    /// absolute targets verbatim (only for chroot images; on a host they point
    /// outside the extraction root).  `..` escapes are always rejected.
    pub fn extract_with(
        &self,
        dest: &std::path::Path,
        overwrite: bool,
        allow_symlinks: bool,
        allow_absolute_symlinks: bool,
        preserve: bool,
    ) -> Result<usize> {
        let mut issues = Vec::new();
        let mut total_bytes = 0u64;
        extract_preflight(
            self,
            "/",
            dest,
            &[],
            overwrite,
            allow_symlinks,
            allow_absolute_symlinks,
            &mut issues,
            &mut total_bytes,
        )?;
        if !issues.is_empty() {
            let total = issues.len();
            let mut msg = format!(
                "extract: preflight found {total} issue(s); nothing was written:\n"
            );
            for issue in issues.iter().take(20) {
                msg.push_str("  - ");
                msg.push_str(issue);
                msg.push('\n');
            }
            if total > 20 {
                msg.push_str(&format!("  ... and {} more\n", total - 20));
            }
            msg.push_str(
                "Resolve the paths above, or use overwrite=True / allow_symlinks=True in Python, or --overwrite / --allow-symlinks / --allow-absolute-symlinks in the CLI, as appropriate.",
            );
            return Err(Error::new(msg));
        }
        #[cfg(unix)]
        if total_bytes > 0 {
            if let Some(free) = extract_free_bytes(dest) {
                if total_bytes > free {
                    return Err(Error::new(format!(
                        "extract: destination has {free} bytes free but the tree needs {total_bytes}; \
                         nothing was written. Free space or choose another destination.",
                    )));
                }
            }
        }
        let root = ExtractDir::open_root(dest)?;
        let mut n = 0usize;
        extract_walk(self, "/", &root, dest, &[], &mut n, overwrite, allow_symlinks,
                     allow_absolute_symlinks, preserve)?;
        if preserve {
            let st = self.stat("/")?;
            root.apply_meta(
                st.mode as u32,
                if st.mtime != 0 { Some(st.mtime) } else { None },
            )?;
        }
        Ok(n)
    }

    /// Recursively list a directory tree (bounded depth).
    pub fn walk(&self, path: &str, depth: usize) -> Result<Vec<UnifiedEntry>> {
        if !(1..=32).contains(&depth) {
            return Err(Error::new(format!(
                "max_depth must be between 1 and 32 (got {depth})"
            )));
        }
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
