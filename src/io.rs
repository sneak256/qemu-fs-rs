// SPDX-License-Identifier: GPL-2.0-or-later
//! Block device abstraction.
//!
//! Every image format reader is itself a `BlockDevice`, so formats can be
//! stacked (an image inside a partition inside a qcow2, etc.).

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone)]
pub struct Error {
    pub msg: String,
}

impl Error {
    pub fn new<S: Into<String>>(msg: S) -> Self {
        Error { msg: msg.into() }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.msg)
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::new(format!("io error: {e}"))
    }
}

pub type Res<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// A random-access, read-only block device.
pub trait BlockDevice: Send + Sync {
    /// Total size in bytes.
    fn size(&self) -> u64;
    /// Read exactly `buf.len()` bytes at `offset`. Short/out-of-range reads are
    /// zero filled (mirrors QEMU's behaviour of zero-extending past EOF).
    fn read_at(&self, buf: &mut [u8], offset: u64) -> Result<()>;
    /// Write exactly `buf.len()` bytes at `offset`.
    fn write_at(&self, _buf: &[u8], _offset: u64) -> Result<()> {
        Err(Error::new(format!(
            "{}: device is read-only",
            self.format_name()
        )))
    }
    /// True when `write_at` can succeed.
    fn writable(&self) -> bool {
        false
    }
    /// Grow the underlying storage to at least `len` bytes. Only file-backed
    /// devices and wrappers around them implement this; images that cannot
    /// grow keep the default error.
    fn ensure_len(&self, _len: u64) -> Result<()> {
        Err(Error::new(format!(
            "{}: this device cannot grow",
            self.format_name()
        )))
    }
    /// Short human readable description, used for `info()`.
    fn describe(&self) -> Vec<(String, String)> {
        Vec::new()
    }
    /// Format name ("qcow2", "vmdk", ...)
    fn format_name(&self) -> &'static str;
}

/// Read a byte range, returning a Vec (short reads zero filled).
pub fn read_vec(dev: &dyn BlockDevice, offset: u64, len: usize) -> Result<Vec<u8>> {
    let mut v = vec![0u8; len];
    dev.read_at(&mut v, offset)?;
    Ok(v)
}

/// Zero-fill a byte range in chunks. Used by whole-image rebuild writers to
/// scrub deleted data left beyond the new image extent when the underlying
/// device cannot be shrunk (raw files, qcow2 and other fixed-size containers).
pub(crate) fn zero_range(dev: &dyn BlockDevice, from: u64, to: u64) -> Result<()> {
    if from >= to {
        return Ok(());
    }
    const CHUNK: usize = 1 << 20;
    let zeros = vec![0u8; CHUNK];
    let mut off = from;
    while off < to {
        let n = ((to - off) as usize).min(CHUNK);
        dev.write_at(&zeros[..n], off)?;
        off += n as u64;
    }
    Ok(())
}

/// Lazily creates `<path>.bak` on the first write.  Opening an image with
/// `backup=True` must not copy anything by itself: a sparse 4 GiB disk would
/// otherwise turn into a dense 4 GiB file before the user asks to modify it.
/// The copy keeps holes with SEEK_DATA/SEEK_HOLE and is written to a unique
/// temporary name; it is installed with RENAME_NOREPLACE (hard_link fallback)
/// so an interrupted copy can never be mistaken for a complete `.bak`.
pub struct BackupDevice {
    inner: Arc<dyn BlockDevice>,
    source: PathBuf,
    state: Mutex<bool>,
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut p = path.as_os_str().to_os_string();
    p.push(suffix);
    PathBuf::from(p)
}

#[cfg(unix)]
fn precreate_private(path: &Path) -> Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true).mode(0o600);
    Ok(opts.open(path)?)
}

#[cfg(unix)]
fn copy_sparse_fallback(src: &Path, dst: &Path, src_md: &std::fs::Metadata) -> Result<()> {
    let _ = std::fs::remove_file(dst);
    // Pre-create private so there is never a window where the fallback copy
    // is group/world-readable. std::fs::copy preserves the source mode when it
    // finishes; set_permissions is a belt-and-braces for implementations that
    // do not.
    drop(precreate_private(dst)?);
    std::fs::copy(src, dst)?;
    std::fs::set_permissions(dst, src_md.permissions())?;
    Ok(())
}

fn copy_sparse(src: &Path, dst: &Path) -> Result<()> {
    let mut srcf = File::open(src)?;
    let src_md = srcf.metadata()?;
    let size = src_md.len();
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Private while the copy is in progress; fchmod below applies the
        // source mode (e.g. 0600) before the completed backup is installed.
        opts.mode(0o600);
    }
    let mut dstf = opts.open(dst)?;
    dstf.set_len(size)?;
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        let mut off = 0u64;
        while off < size {
            let data = unsafe {
                libc::lseek(srcf.as_raw_fd(), off as libc::off_t, libc::SEEK_DATA)
            };
            if data < 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::ENXIO) {
                    break;
                }
                // The filesystem does not implement SEEK_DATA. Fall back to a
                // normal copy instead of failing the write.
                drop(dstf);
                return copy_sparse_fallback(src, dst, &src_md);
            }
            let hole = unsafe {
                libc::lseek(srcf.as_raw_fd(), data, libc::SEEK_HOLE)
            };
            if hole < 0 {
                drop(dstf);
                return copy_sparse_fallback(src, dst, &src_md);
            }
            off = hole as u64;
            let len = off - data as u64;
            srcf.seek(SeekFrom::Start(data as u64))?;
            dstf.seek(SeekFrom::Start(data as u64))?;
            let mut left = len;
            let mut buf = [0u8; 1 << 20];
            while left > 0 {
                let n = (left.min(buf.len() as u64)) as usize;
                srcf.read_exact(&mut buf[..n])?;
                dstf.write_all(&buf[..n])?;
                left -= n as u64;
            }
        }
    }
    #[cfg(not(unix))]
    {
        drop(dstf);
        std::fs::copy(src, dst)?;
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::io::AsRawFd;
        if unsafe { libc::fchmod(dstf.as_raw_fd(), src_md.permissions().mode() as libc::mode_t) } != 0 {
            return Err(Error::from(std::io::Error::last_os_error()));
        }
    }
    #[cfg(not(unix))]
    {
        dstf.set_permissions(src_md.permissions())?;
    }
    dstf.sync_all()?;
    Ok(())
}

fn install_backup(tmp: &Path, bak: &Path) -> std::io::Result<()> {
    #[cfg(all(unix, any(target_os = "linux", target_os = "android")))]
    {
        use std::os::unix::ffi::OsStrExt;
        let ct = std::ffi::CString::new(tmp.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL in temp path"))?;
        let cb = std::ffi::CString::new(bak.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL in backup path"))?;
        let rc = unsafe {
            libc::renameat2(
                libc::AT_FDCWD,
                ct.as_ptr(),
                libc::AT_FDCWD,
                cb.as_ptr(),
                libc::RENAME_NOREPLACE as libc::c_uint,
            )
        };
        if rc == 0 {
            return Ok(());
        }
        let e = std::io::Error::last_os_error();
        let fallback = matches!(
            e.raw_os_error(),
            Some(libc::EINVAL) | Some(libc::ENOSYS) | Some(libc::ENOTSUP)
        );
        if !fallback {
            return Err(e);
        }
    }
    // Filesystems/filesystems without renameat2: hard_link is also an
    // atomic no-replace install when both names are on the same filesystem.
    std::fs::hard_link(tmp, bak)?;
    let _ = std::fs::remove_file(tmp);
    Ok(())
}

impl BackupDevice {
    pub fn new(inner: Arc<dyn BlockDevice>, source: PathBuf) -> Self {
        BackupDevice { inner, source, state: Mutex::new(false) }
    }

    fn ensure_backup(&self) -> Result<()> {
        let mut done = self.state.lock().unwrap();
        if *done {
            return Ok(());
        }
        let bak = with_suffix(&self.source, ".bak");
        if bak.exists() {
            return Err(Error::new(format!(
                "refusing to overwrite existing backup {}; move it away first",
                bak.display()
            )));
        }
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp = with_suffix(
            &self.source,
            &format!(".bak.tmp.{}.{}", std::process::id(), stamp),
        );
        if let Err(e) = copy_sparse(&self.source, &tmp) {
            let _ = std::fs::remove_file(&tmp);
            return Err(Error::new(format!(
                "cannot create backup {}: {e}",
                bak.display()
            )));
        }
        // renameat2(RENAME_NOREPLACE) is an atomic install that fails with
        // EEXIST if another process created .bak during the copy. On kernels
        // without it, hard_link provides the same no-replace property.
        match install_backup(&tmp, &bak) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let _ = std::fs::remove_file(&tmp);
                return Err(Error::new(format!(
                    "refusing to overwrite existing backup {}; move it away first",
                    bak.display()
                )));
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(Error::new(format!(
                    "cannot install backup {}: {e}",
                    bak.display()
                )));
            }
        }
        *done = true;
        Ok(())
    }
}

impl BlockDevice for BackupDevice {
    fn size(&self) -> u64 { self.inner.size() }
    fn read_at(&self, buf: &mut [u8], offset: u64) -> Result<()> {
        self.inner.read_at(buf, offset)
    }
    fn write_at(&self, buf: &[u8], offset: u64) -> Result<()> {
        self.ensure_backup()?;
        self.inner.write_at(buf, offset)
    }
    fn writable(&self) -> bool { self.inner.writable() }
    fn ensure_len(&self, len: u64) -> Result<()> {
        self.ensure_backup()?;
        self.inner.ensure_len(len)
    }
    fn describe(&self) -> Vec<(String, String)> { self.inner.describe() }
    fn format_name(&self) -> &'static str { self.inner.format_name() }
}

/// A plain file (the "raw" driver and the bottom of every stack).
pub struct FileDevice {
    file: Mutex<File>,
    size: AtomicU64,
    path: PathBuf,
    rw: bool,
    /// Duplicate of the locked file description. `dup` shares the flock with
    /// the original fd, so the lock survives as long as any writable Image
    /// object is alive, even if the first one is dropped.
    _lock_fd: Option<Arc<File>>,
}

/// Files this process holds a writable flock on. Re-opening the same image
/// inside one process must not trip over its own lock, while another qemu-fs
/// process still gets refused.
fn held_locks() -> &'static Mutex<HashMap<PathBuf, Weak<File>>> {
    static HELD: std::sync::OnceLock<Mutex<HashMap<PathBuf, Weak<File>>>> =
        std::sync::OnceLock::new();
    HELD.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Ask the kernel whether another process holds a traditional fcntl write
/// lock - the kind QEMU and qemu-img take. F_GETLK is a query: it does not
/// acquire anything, so it cannot leak a lock on filesystems with quirky
/// lock handling (overlayfs in containers, for instance).
#[cfg(unix)]
fn foreign_write_lock(f: &File) -> Option<String> {
    use std::os::unix::io::AsRawFd;
    let mut fl: libc::flock = unsafe { std::mem::zeroed() };
    fl.l_type = libc::F_WRLCK as libc::c_short;
    fl.l_whence = libc::SEEK_SET as libc::c_short;
    fl.l_start = 0;
    fl.l_len = 0;
    let rc = unsafe { libc::fcntl(f.as_raw_fd(), libc::F_GETLK, &mut fl) };
    if rc != 0 {
        return None;
    }
    if fl.l_type == libc::F_UNLCK as libc::c_short || fl.l_pid == std::process::id() as libc::pid_t {
        return None;
    }
    Some(format!("pid {} holds a write lock", fl.l_pid))
}

impl FileDevice {
    /// Open an image read-only. Writing needs an explicit request.
    pub fn open<P: AsRef<Path>>(path: P) -> Result<FileDevice> {
        Self::open_with(path, false)
    }

    /// Open an image read-only or read-write. A writable open never silently
    /// degrades to read-only: if the file cannot be opened for writing the
    /// caller gets an error instead of a device that quietly rejects writes.
    pub fn open_with<P: AsRef<Path>>(path: P, writable: bool) -> Result<FileDevice> {
        let path = path.as_ref().to_path_buf();
        let mut opts = OpenOptions::new();
        opts.read(true);
        if writable {
            opts.write(true);
        }
        let file = opts
            .open(&path)
            .map_err(|e| Error::new(format!("cannot open {}: {e}", path.display())))?;
        let size = file.metadata()?.len();
        let mut lock_fd = None;
        if writable {
            #[cfg(unix)]
            {
                use std::os::unix::io::AsRawFd;
                if let Some(holder) = foreign_write_lock(&file) {
                    return Err(Error::new(format!(
                        "cannot open {} writable: another process holds a write lock ({holder}). \
                         Close that process (QEMU/qemu-img and a second qemu-fs both take it) \
                         or work on a copy, or use backup=True with a separate copy.",
                        path.display()
                    )));
                }
                let key = path.canonicalize().unwrap_or_else(|_| path.clone());
                let mut held = held_locks().lock().unwrap();
                let existing = held.get(&key).and_then(Weak::upgrade);
                if let Some(lock) = existing {
                    lock_fd = Some(lock);
                } else {
                    let rc =
                        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
                    if rc != 0 {
                        let e = std::io::Error::last_os_error();
                        return Err(Error::new(format!(
                            "cannot open {} writable: the image is locked by another process ({e}). \
                             Close QEMU/qemu-img or open a copy, or use backup=True with a separate copy.",
                            path.display()
                        )));
                    }
                    let clone = file.try_clone().map_err(|e| {
                        Error::new(format!("cannot duplicate lock fd for {}: {e}", path.display()))
                    })?;
                    let lock = Arc::new(clone);
                    held.insert(key.clone(), Arc::downgrade(&lock));
                    lock_fd = Some(lock);
                }
            }
        }
        Ok(FileDevice {
            file: Mutex::new(file),
            size: AtomicU64::new(size),
            path,
            rw: writable,
            _lock_fd: lock_fd,
        })
    }

    pub fn writable_file(&self) -> bool {
        self.rw
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl BlockDevice for FileDevice {
    fn size(&self) -> u64 {
        self.size.load(Ordering::Relaxed)
    }

    fn read_at(&self, buf: &mut [u8], offset: u64) -> Result<()> {
        let mut f = self.file.lock().unwrap();
        let want = buf.len() as u64;
        // Zero-extend past EOF like QEMU does for the protocol layer.
        let size = self.size.load(Ordering::Relaxed);
        let avail = size.saturating_sub(offset).min(want);
        if avail < want {
            for b in buf.iter_mut() {
                *b = 0;
            }
        }
        if avail == 0 {
            return Ok(());
        }
        f.seek(SeekFrom::Start(offset))?;
        f.read_exact(&mut buf[..avail as usize])?;
        Ok(())
    }

    fn write_at(&self, buf: &[u8], offset: u64) -> Result<()> {
        if !self.rw {
            return Err(Error::new(format!(
                "{}: opened read-only",
                self.path.display()
            )));
        }
        let size = self.size.load(Ordering::Relaxed);
        let end = offset + buf.len() as u64;
        if end > size {
            return Err(Error::new(format!(
                "raw: write past end of image ({} > {})",
                end, size
            )));
        }
        let mut f = self.file.lock().unwrap();
        f.seek(SeekFrom::Start(offset))?;
        f.write_all(buf)?;
        f.flush()?;
        Ok(())
    }

    fn writable(&self) -> bool {
        self.rw
    }

    fn ensure_len(&self, len: u64) -> Result<()> {
        if !self.rw {
            return Err(Error::new(format!(
                "{}: opened read-only, cannot grow",
                self.path.display()
            )));
        }
        if len > self.size.load(Ordering::Relaxed) {
            let f = self.file.lock().unwrap();
            f.set_len(len)?;
            self.size.store(len, Ordering::Relaxed);
        }
        Ok(())
    }

    fn format_name(&self) -> &'static str {
        "raw"
    }

    fn describe(&self) -> Vec<(String, String)> {
        vec![("file".into(), self.path.display().to_string())]
    }
}

/// A window into another device (a partition, an extent, ...).
pub struct SubDevice {
    pub parent: Arc<dyn BlockDevice>,
    pub base: u64,
    pub len: u64,
    pub label: String,
}

impl SubDevice {
    pub fn new(parent: Arc<dyn BlockDevice>, base: u64, len: u64, label: impl Into<String>) -> Self {
        let plen = parent.size();
        let base = base.min(plen);
        let len = len.min(plen - base);
        SubDevice {
            parent,
            base,
            len,
            label: label.into(),
        }
    }
}

impl BlockDevice for SubDevice {
    fn size(&self) -> u64 {
        self.len
    }

    fn read_at(&self, buf: &mut [u8], offset: u64) -> Result<()> {
        let want = buf.len() as u64;
        let avail = self.len.saturating_sub(offset).min(want);
        if avail < want {
            for b in buf.iter_mut() {
                *b = 0;
            }
        }
        if avail == 0 {
            return Ok(());
        }
        self.parent.read_at(&mut buf[..avail as usize], self.base + offset)
    }

    fn write_at(&self, buf: &[u8], offset: u64) -> Result<()> {
        if offset + buf.len() as u64 > self.len {
            return Err(Error::new("partition: write past end of partition"));
        }
        self.parent.write_at(buf, self.base + offset)
    }

    fn writable(&self) -> bool {
        self.parent.writable()
    }

    fn format_name(&self) -> &'static str {
        "partition"
    }

    fn describe(&self) -> Vec<(String, String)> {
        vec![
            ("label".into(), self.label.clone()),
            ("offset".into(), self.base.to_string()),
            ("length".into(), self.len.to_string()),
        ]
    }
}

// ---------------------------------------------------------------------------
// little/big endian helpers
// ---------------------------------------------------------------------------

pub fn be16(b: &[u8]) -> u16 {
    u16::from_be_bytes([b[0], b[1]])
}
pub fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}
pub fn be64(b: &[u8]) -> u64 {
    u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}
pub fn le16(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}
pub fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}
pub fn le64(b: &[u8]) -> u64 {
    u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}
/// Unaligned little-endian u32 at `off`.
pub fn rd_le16(buf: &[u8], off: usize) -> u16 {
    le16(&buf[off..off + 2])
}
pub fn rd_be16(buf: &[u8], off: usize) -> u16 {
    be16(&buf[off..off + 2])
}
pub fn rd_le32(buf: &[u8], off: usize) -> u32 {
    le32(&buf[off..off + 4])
}
pub fn rd_le64(buf: &[u8], off: usize) -> u64 {
    le64(&buf[off..off + 8])
}
pub fn rd_be32(buf: &[u8], off: usize) -> u32 {
    be32(&buf[off..off + 4])
}
pub fn rd_be64(buf: &[u8], off: usize) -> u64 {
    be64(&buf[off..off + 8])
}

/// Inflate at most `expected` bytes. Refuses streams that expand further, so a
/// crafted image cannot turn into a decompression bomb.
pub fn zlib_decompress(src: &[u8], expected: usize) -> Result<Vec<u8>> {
    use flate2::read::ZlibDecoder;
    use std::io::Read;
    if expected > 1 << 30 {
        return Err(Error::new(format!(
            "zlib: refusing to inflate {expected} bytes (limit 1 GiB)"
        )));
    }
    let mut out = Vec::with_capacity(expected.min(1 << 20));
    let d = ZlibDecoder::new(src);
    d.take(expected as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|e| Error::new(format!("zlib: {e}")))?;
    if out.len() > expected {
        return Err(Error::new(format!(
            "zlib: stream inflates past the expected {expected} bytes"
        )));
    }
    Ok(out)
}


// ---------------------------------------------------------------------------
// Block cache
// ---------------------------------------------------------------------------

/// Read-through block cache with write invalidation.
///
/// Filesystem drivers do a lot of small reads (bitmaps, directory blocks,
/// MFT records). Without caching every one turns into a `pread`; this keeps
/// the hot ones in memory. Writes punch through and drop the affected block.
pub struct CachedDevice {
    inner: Arc<dyn BlockDevice>,
    block: u64,
    capacity: usize,
    map: Mutex<HashMap<u64, Arc<Vec<u8>>>>,
    order: Mutex<Vec<u64>>,
}

impl CachedDevice {
    pub fn new(inner: Arc<dyn BlockDevice>, block: u64, capacity: usize) -> CachedDevice {
        CachedDevice {
            inner,
            block,
            capacity: capacity.max(4),
            map: Mutex::new(HashMap::new()),
            order: Mutex::new(Vec::new()),
        }
    }

    /// Wrap unless the device is already cached.
    pub fn wrap(inner: Arc<dyn BlockDevice>) -> Arc<dyn BlockDevice> {
        if inner.describe().iter().any(|(k, _)| k == "cache") {
            return inner;
        }
        Arc::new(CachedDevice::new(inner, 64 * 1024, 256))
    }

    fn touch(&self, key: u64) {
        let mut order = self.order.lock().unwrap();
        if let Some(p) = order.iter().position(|k| *k == key) {
            order.remove(p);
        }
        order.push(key);
        while order.len() > self.capacity {
            let evict = order.remove(0);
            self.map.lock().unwrap().remove(&evict);
        }
    }

    fn block_of(&self, off: u64) -> (u64, usize, usize) {
        let key = off / self.block;
        let start = key * self.block;
        let in_block = (off - start) as usize;
        (key, start as usize, in_block)
    }

    fn load(&self, key: u64) -> Result<Arc<Vec<u8>>> {
        if let Some(v) = self.map.lock().unwrap().get(&key) {
            return Ok(v.clone());
        }
        let start = key * self.block;
        let size = self.inner.size();
        let len = if start >= size {
            0
        } else {
            (size - start).min(self.block) as usize
        };
        let data = Arc::new(read_vec(&*self.inner, start, len)?);
        self.map.lock().unwrap().insert(key, data.clone());
        self.touch(key);
        Ok(data)
    }
}

impl BlockDevice for CachedDevice {
    fn size(&self) -> u64 {
        self.inner.size()
    }

    fn read_at(&self, buf: &mut [u8], offset: u64) -> Result<()> {
        let mut done = 0usize;
        while done < buf.len() {
            let off = offset + done as u64;
            let (key, start, in_block) = self.block_of(off);
            let blk = self.load(key)?;
            let avail = blk.len().saturating_sub(in_block);
            if avail == 0 {
                for b in &mut buf[done..] {
                    *b = 0;
                }
                return Ok(());
            }
            let n = avail.min(buf.len() - done);
            buf[done..done + n].copy_from_slice(&blk[in_block..in_block + n]);
            done += n;
            let _ = start;
        }
        Ok(())
    }

    fn write_at(&self, buf: &[u8], offset: u64) -> Result<()> {
        self.inner.write_at(buf, offset)?;
        // drop every block the write touched
        let first = offset / self.block;
        let last = (offset + buf.len() as u64).saturating_sub(1) / self.block;
        let mut map = self.map.lock().unwrap();
        for k in first..=last {
            map.remove(&k);
        }
        Ok(())
    }

    fn writable(&self) -> bool {
        self.inner.writable()
    }

    fn ensure_len(&self, len: u64) -> Result<()> {
        self.inner.ensure_len(len)
    }

    fn format_name(&self) -> &'static str {
        self.inner.format_name()
    }

    fn describe(&self) -> Vec<(String, String)> {
        let mut v = self.inner.describe();
        v.push(("cache".into(), format!("{} x {} KiB", self.capacity, self.block / 1024)));
        v
    }
}

/// Write helper that also works on read-only devices (returns the error).
pub fn write_all(dev: &dyn BlockDevice, offset: u64, data: &[u8]) -> Result<()> {
    dev.write_at(data, offset)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn fallback_precreates_private_file_and_keeps_source_mode() {
        let dir = std::env::temp_dir().join(format!(
            "qfs_fallback_{}_{}", std::process::id(), std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("src");
        let dst = dir.join("dst");
        std::fs::write(&src, b"fallback").unwrap();
        std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o600)).unwrap();
        let src_md = std::fs::metadata(&src).unwrap();

        let f = precreate_private(&dst).unwrap();
        assert_eq!(std::fs::metadata(&dst).unwrap().permissions().mode() & 0o777, 0o600);
        drop(f);
        copy_sparse_fallback(&src, &dst, &src_md).unwrap();
        assert_eq!(std::fs::metadata(&dst).unwrap().permissions().mode() & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// In-memory block device. Used by the fuzz harness and by tests that need a
/// device without touching the filesystem; it is deliberately read-only so a
/// mutated image can never be written back.
pub struct MemDevice {
    data: Vec<u8>,
}

impl MemDevice {
    pub fn new(data: Vec<u8>) -> Self {
        MemDevice { data }
    }
}

impl BlockDevice for MemDevice {
    fn size(&self) -> u64 {
        self.data.len() as u64
    }

    fn read_at(&self, buf: &mut [u8], offset: u64) -> Result<()> {
        let len = self.data.len() as u64;
        let start = offset.min(len) as usize;
        let avail = (len - start as u64) as usize;
        let n = avail.min(buf.len());
        buf[..n].copy_from_slice(&self.data[start..start + n]);
        for b in buf[n..].iter_mut() {
            *b = 0;
        }
        Ok(())
    }

    fn format_name(&self) -> &'static str {
        "memory"
    }
}
