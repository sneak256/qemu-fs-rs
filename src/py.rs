// SPDX-License-Identifier: GPL-2.0-or-later
//! Python bindings (PyO3).

use crate::android_super;
use crate::format;
use crate::fs::{self, ext::OpenOptions as ExtOpenOptions, mkfs as mkfs_impl, FsKind, StreamState};

fn qemu_fs_ext_opts(replay: bool, force: bool) -> ExtOpenOptions {
    ExtOpenOptions { replay_journal: replay, force }
}
use crate::io::{self, BackupDevice, BlockDevice, SubDevice};
use crate::lvm;
use crate::partition;
use pyo3::exceptions::{
    PyFileExistsError, PyFileNotFoundError, PyIsADirectoryError, PyNotADirectoryError,
    PyNotImplementedError, PyOSError, PyRuntimeError, PyValueError,
};
use pyo3::prelude::*;
use pyo3::types::{
    PyByteArray, PyByteArrayMethods, PyBytes, PyBytesMethods, PyDict, PyList, PySlice, PyString,
};
use std::sync::Arc;

fn err(e: io::Error) -> PyErr {
    let msg = e.to_string();
    let lower = msg.to_ascii_lowercase();
    // Map common POSIX path failures to standard Python exception classes so
    // callers can use `except FileNotFoundError:` and friends. Other errors
    // (malformed images, read-only filesystems, unsupported features) stay
    // RuntimeError.
    if lower.contains("not a directory") {
        PyNotADirectoryError::new_err(msg)
    } else if lower.contains("is a directory") {
        PyIsADirectoryError::new_err(msg)
    } else if lower.contains("already exists") || lower.contains("file exists") {
        PyFileExistsError::new_err(msg)
    } else if lower.contains("directory not empty") || lower.contains("is not empty") {
        PyOSError::new_err(msg)
    } else if lower.contains("no such file or directory")
        || lower.contains("missing component")
        || lower.contains(": not found")
        || lower.contains("not found:")
    {
        // Path lookups use "...: <path>: not found" / "missing component";
        // host OS errors include "No such file or directory". Attribute/stream
        // style messages ("ntfs: attribute ... not found") stay RuntimeError.
        PyFileNotFoundError::new_err(msg)
    } else {
        PyRuntimeError::new_err(msg)
    }
}

fn super_replay_err() -> PyErr {
    PyRuntimeError::new_err(
        "journal replay/force is not supported on Android super logical partitions; \
         open the partition read-only or use a raw extracted image",
    )
}

/// Accept bytes-like objects and report `str` as a user error, not a PyO3
/// extraction failure such as "Can't extract 'str' to 'Vec'".
fn bytes_arg(obj: &Bound<'_, PyAny>) -> PyResult<Vec<u8>> {
    if obj.is_instance_of::<PyString>() {
        return Err(PyRuntimeError::new_err(
            "data must be bytes, not str; encode it first, e.g. text.encode('utf-8')",
        ));
    }
    obj.extract::<Vec<u8>>().map_err(|_| {
        PyRuntimeError::new_err("data must be bytes or bytearray")
    })
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn fmt_ts(ts: u64) -> String {
    if ts == 0 {
        return String::new();
    }
    let days = (ts / 86_400) as i64;
    let secs = ts % 86_400;
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} UTC",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

/// Directory entry. `inode` is a 32-bit view of the filesystem inode number:
/// nids differing by 2^32 can share it, so do not use it as a unique key; use
/// `path` for identity within one image.
#[pyclass(module = "qemu_fs")]
#[derive(Clone)]
pub struct Entry {
    #[pyo3(get)]
    pub name: String,
    #[pyo3(get)]
    pub path: String,
    #[pyo3(get)]
    pub is_dir: bool,
    #[pyo3(get)]
    pub is_symlink: bool,
    #[pyo3(get)]
    pub size: u64,
    #[pyo3(get)]
    pub mode: u16,
    pub inode64: u64,
    #[pyo3(get)]
    pub mtime: String,
    /// Raw Unix timestamp in seconds (0 when the filesystem has no mtime).
    #[pyo3(get)]
    pub mtime_unix: u64,
    #[pyo3(get)]
    pub link_target: Option<String>,
    /// Hard link count; `None` when the filesystem does not report one
    /// (provided by ext, NTFS and APFS).
    #[pyo3(get)]
    pub nlink: Option<u32>,
}

#[pymethods]
impl Entry {
    /// 32-bit view of the filesystem inode number (low 32 bits of
    /// `inode64`).  Inode numbers above 2^32 are truncated and can collide,
    /// so this is only for display/compatibility, never a unique key.
    #[getter]
    fn inode(&self) -> u32 {
        self.inode64 as u32
    }

    /// Full 64-bit inode number.  APFS system volumes in a volume group use
    /// inode numbers with bit 59 set.
    #[getter]
    fn inode64(&self) -> u64 {
        self.inode64
    }

    fn __repr__(&self) -> String {
        let kind = if self.is_dir {
            "dir"
        } else if self.is_symlink {
            "link"
        } else {
            "file"
        };
        format!(
            "<Entry {} {kind} size={} mode={:o}>",
            self.path, self.size, self.mode
        )
    }

    fn to_dict(&self, py: Python) -> PyResult<Py<PyDict>> {
        let d = PyDict::new(py);
        d.set_item("name", &self.name)?;
        d.set_item("path", &self.path)?;
        d.set_item("is_dir", self.is_dir)?;
        d.set_item("is_symlink", self.is_symlink)?;
        d.set_item("size", self.size)?;
        d.set_item("mode", self.mode)?;
        d.set_item("mode_str", format!("{:04o}", self.mode & 0o7777))?;
        d.set_item("inode", self.inode64 as u32)?;
        d.set_item("inode64", self.inode64)?;
        d.set_item("mtime", &self.mtime)?;
        d.set_item("mtime_unix", self.mtime_unix)?;
        d.set_item("link_target", &self.link_target)?;
        d.set_item("nlink", self.nlink)?;
        Ok(d.unbind())
    }
}

impl From<fs::UnifiedEntry> for Entry {
    fn from(e: fs::UnifiedEntry) -> Entry {
        Entry {
            name: e.name,
            path: e.path,
            is_dir: e.is_dir,
            is_symlink: e.is_symlink,
            size: e.size,
            mode: e.mode,
            inode64: e.inode64,
            mtime: fmt_ts(e.mtime),
            mtime_unix: e.mtime,
            link_target: e.link_target,
            nlink: e.nlink,
        }
    }
}

#[pyclass(module = "qemu_fs")]
pub struct Partition {
    #[pyo3(get)]
    pub index: usize,
    #[pyo3(get)]
    pub scheme: String,
    #[pyo3(get)]
    pub kind: String,
    #[pyo3(get)]
    pub label: String,
    #[pyo3(get)]
    pub start: u64,
    #[pyo3(get)]
    pub length: u64,
    #[pyo3(get)]
    pub bootable: bool,
    #[pyo3(get)]
    pub uuid: String,
    parent: Arc<dyn BlockDevice>,
}

#[pymethods]
impl Partition {
    fn __repr__(&self) -> String {
        format!(
            "<Partition {} {} start={} len={} label={:?}>",
            self.index, self.kind, self.start, self.length, self.label
        )
    }

    /// Open this partition as an independent block device.
    fn open(&self) -> Image {
        let dev = Arc::new(SubDevice::new(
            self.parent.clone(),
            self.start,
            self.length,
            format!("partition{}", self.index),
        ));
        Image {
            dev,
            path: format!("{}#{}", "<partition>", self.index),
            format: "partition".into(),
        }
    }

    /// Auto-detect and open the filesystem inside this partition.
    fn filesystem(&self) -> PyResult<Filesystem> {
        let dev: Arc<dyn BlockDevice> = Arc::new(SubDevice::new(
            self.parent.clone(),
            self.start,
            self.length,
            format!("partition{}", self.index),
        ));
        let k = fs::detect(dev).map_err(err)?;
        Ok(Filesystem { kind_name: k.kind().to_string(), fs: std::sync::Arc::new(k) })
    }
}


/// A logical volume discovered by LVM2 metadata scanning.  The volume is
/// read-only; use `.open()` to get an `Image` view or `.filesystem()` to
/// auto-detect the filesystem on top of it.
#[pyclass(module = "qemu_fs")]
pub struct LvmVolume {
    #[pyo3(get)]
    pub vg: String,
    #[pyo3(get)]
    pub name: String,
    #[pyo3(get)]
    pub uuid: String,
    #[pyo3(get)]
    pub size: u64,
    #[pyo3(get)]
    pub status: Vec<String>,
    #[pyo3(get)]
    pub available: bool,
    #[pyo3(get)]
    pub reason: Option<String>,
    inner: lvm::LvmVolume,
}

#[pymethods]
impl LvmVolume {
    fn __repr__(&self) -> String {
        format!(
            "<LvmVolume {}/{} size={} available={}>",
            self.vg, self.name, self.size, self.available
        )
    }

    /// Open this logical volume as an independent read-only Image.
    fn open(&self) -> PyResult<Image> {
        let dev = self.inner.device().map_err(err)?;
        Ok(Image {
            dev,
            path: format!("lvm://{}/{}", self.vg, self.name),
            format: "lvm".into(),
        })
    }

    /// Auto-detect and open the filesystem inside this logical volume.
    fn filesystem(&self) -> PyResult<Filesystem> {
        let dev = self.inner.device().map_err(err)?;
        let k = fs::detect(dev).map_err(err)?;
        Ok(Filesystem { kind_name: k.kind().to_string(), fs: std::sync::Arc::new(k) })
    }

    /// Format-specific metadata as a dict.
    fn info(&self, py: Python) -> PyResult<Py<PyDict>> {
        let d = PyDict::new(py);
        for (k, v) in self.inner.describe() {
            d.set_item(k, v)?;
        }
        Ok(d.unbind())
    }
}

/// A logical partition discovered inside an Android `super` image.
/// Read-only; use `.open()` for an Image view or `.filesystem()` to detect
/// the filesystem inside it.
#[pyclass(module = "qemu_fs")]
pub struct SuperPartition {
    #[pyo3(get)]
    pub name: String,
    #[pyo3(get)]
    pub group: String,
    #[pyo3(get)]
    pub slot: u32,
    #[pyo3(get)]
    pub attributes: u32,
    #[pyo3(get)]
    pub size: u64,
    #[pyo3(get)]
    pub readonly: bool,
    #[pyo3(get)]
    pub disabled: bool,
    #[pyo3(get)]
    pub available: bool,
    #[pyo3(get)]
    pub reason: Option<String>,
    inner: android_super::SuperPartition,
}

#[pymethods]
impl SuperPartition {
    fn __repr__(&self) -> String {
        format!(
            "<SuperPartition {} group={} size={} available={}>",
            self.name, self.group, self.size, self.available
        )
    }

    /// Open this logical partition as an independent read-only Image.
    fn open(&self) -> PyResult<Image> {
        let dev = self.inner.device().map_err(err)?;
        Ok(Image {
            dev,
            path: format!("super://{}", self.name),
            format: "android_super".into(),
        })
    }

    /// Auto-detect and open the filesystem inside this logical partition.
    fn filesystem(&self) -> PyResult<Filesystem> {
        let dev = self.inner.device().map_err(err)?;
        let k = fs::detect(dev).map_err(err)?;
        Ok(Filesystem { kind_name: k.kind().to_string(), fs: std::sync::Arc::new(k) })
    }

    /// Metadata as a dict.
    fn info(&self, py: Python) -> PyResult<Py<PyDict>> {
        let d = PyDict::new(py);
        for (k, v) in self.inner.describe() {
            d.set_item(k, v)?;
        }
        Ok(d.unbind())
    }
}

/// Streaming reader or writer over one file. Read mode (`open(path)`) fetches
/// bytes in 1 MiB slices; write mode (`open(path, "wb")`) accepts bounded
/// `write()` chunks and commits on `close()`.
#[pyclass(module = "qemu_fs")]
pub struct File {
    fs: Arc<FsKind>,
    path: String,
    pos: u64,
    size: u64,
    writer: Option<StreamState>,
}

impl Drop for File {
    fn drop(&mut self) {
        if let Some(st) = self.writer.take() {
            self.fs.abort_write(st);
        }
    }
}

impl File {
    fn read_chunk(&mut self, want: usize) -> Result<Option<Vec<u8>>, io::Error> {
        if self.writer.is_some() {
            return Err(io::Error::new("file is open for writing"));
        }
        if want == 0 || self.pos >= self.size {
            return Ok(None);
        }
        let take = ((self.size - self.pos) as usize).min(want);
        let data = self.fs.read_range(&self.path, self.pos, take, false)?;
        if data.is_empty() {
            self.pos = self.size;
            return Ok(None);
        }
        self.pos += data.len() as u64;
        Ok(Some(data))
    }

    fn abort_writer(&mut self) {
        if let Some(st) = self.writer.take() {
            self.fs.abort_write(st);
        }
        self.pos = 0;
        self.size = 0;
    }

    /// Feed a slice that contains no Python allocations; produces no PyO3
    /// error object while a borrowed bytearray slice is alive.
    fn write_slice_raw(&mut self, data: &[u8]) -> std::result::Result<u64, io::Error> {
        if data.is_empty() {
            return Ok(0);
        }
        for chunk in data.chunks(1 << 20) {
            let res = {
                let st = self.writer.as_mut().unwrap();
                self.fs.write_chunk(st, chunk)
            };
            if let Err(e) = res {
                return Err(e);
            }
            self.pos += chunk.len() as u64;
            self.size = self.pos;
        }
        Ok(data.len() as u64)
    }

    fn finish_write_io(&mut self, res: std::result::Result<u64, io::Error>) -> PyResult<u64> {
        match res {
            Ok(n) => Ok(n),
            Err(e) => {
                self.abort_writer();
                Err(err(e))
            }
        }
    }
}

#[pymethods]
impl File {
    /// File size in bytes.
    #[getter]
    fn size(&self) -> u64 {
        self.size
    }

    /// Current offset.
    #[getter]
    fn pos(&self) -> u64 {
        self.pos
    }

    fn tell(&self) -> u64 {
        self.pos
    }

    /// Read up to `size` bytes (default 1 MiB; negative reads to EOF, which
    /// re-creates the memory problem the streaming API exists to avoid).
    #[pyo3(signature = (size=1048576))]
    fn read(&mut self, size: i64) -> PyResult<Vec<u8>> {
        if self.writer.is_some() {
            return Err(PyRuntimeError::new_err("file is open for writing"));
        }
        let remaining = self.size.saturating_sub(self.pos) as usize;
        let want = if size < 0 { remaining } else { (size as usize).min(remaining) };
        let mut out = Vec::with_capacity(want.min(8 << 20));
        let mut left = want;
        while left > 0 {
            let take = left.min(1 << 20);
            match self.read_chunk(take) {
                Ok(Some(b)) => {
                    left -= b.len();
                    out.extend_from_slice(&b);
                }
                Ok(None) => break,
                Err(e) => return Err(err(e)),
            }
        }
        Ok(out)
    }

    /// Iterate the file from the current offset in `chunk_size` blocks.
    #[pyo3(signature = (chunk_size=1048576))]
    fn chunks(&self, chunk_size: usize) -> PyResult<FileChunks> {
        if self.writer.is_some() {
            return Err(PyRuntimeError::new_err("file is open for writing"));
        }
        Ok(FileChunks {
            fs: self.fs.clone(),
            path: self.path.clone(),
            pos: self.pos,
            size: self.size,
            chunk: chunk_size.max(1),
        })
    }

    /// Write bytes-like data to a file opened with mode `"wb"`; returns the
    /// number of bytes accepted. The input is consumed in 1 MiB slices (without
    /// copying a whole bytes/bytearray/memoryview), so peak memory stays about
    /// one caller chunk plus the filesystem's 1 MiB flush buffer. The
    /// inode/directory entry is committed on `close()` (or leaving a `with`
    /// block). If the file was opened for reading this raises RuntimeError.
    fn write(&mut self, py: Python<'_>, data: &Bound<'_, PyAny>) -> PyResult<u64> {
        if self.writer.is_none() {
            return Err(PyRuntimeError::new_err("file is not open for writing"));
        }
        if data.is_instance_of::<PyString>() {
            return Err(PyRuntimeError::new_err(
                "data must be bytes, not str; encode it first, e.g. text.encode('utf-8')",
            ));
        }
        // bytes: immutable, zero-copy for the whole write.
        if let Ok(b) = data.downcast::<PyBytes>() {
            let res = self.write_slice_raw(b.as_bytes());
            return self.finish_write_io(res);
        }
        // bytearray: borrow the buffer only for pure-Rust chunks; no Python
        // API calls (even raising an exception) happen while the slice lives.
        if let Ok(ba) = data.downcast::<PyByteArray>() {
            let res = {
                let slice = unsafe { ba.as_bytes() };
                self.write_slice_raw(slice)
            };
            return self.finish_write_io(res);
        }
        // Other bytes-like objects / sequences (e.g. memoryview): slice via
        // Python so each temporary conversion is at most 1 MiB. Fall back to
        // the old whole-object extraction if the object is not sliceable.
        let len = match data.len() {
            Ok(n) => n,
            Err(_) => {
                let _ = PyErr::take(py);
                let bytes = bytes_arg(data)?;
                let res = self.write_slice_raw(&bytes);
                return self.finish_write_io(res);
            }
        };
        let mut total = 0u64;
        let mut start = 0usize;
        while start < len {
            let end = (start + (1 << 20)).min(len);
            let slice = PySlice::new(py, start as isize, end as isize, 1);
            let piece = match data.get_item(&slice) {
                Ok(p) => p,
                Err(_) if total == 0 => {
                    // Not sliceable: preserve whole-object bytes_arg error text.
                    let _ = PyErr::take(py);
                    let bytes = bytes_arg(data)?;
                    let res = self.write_slice_raw(&bytes);
                    return self.finish_write_io(res);
                }
                Err(_) => {
                    self.abort_writer();
                    return Err(PyRuntimeError::new_err(format!(
                        "cannot slice data at byte offset {start}"
                    )));
                }
            };
            let bytes = match bytes_arg(&piece) {
                Ok(v) => v,
                Err(e) => {
                    self.abort_writer();
                    return Err(e);
                }
            };
            let res = self.write_slice_raw(&bytes);
            if let Err(e) = res {
                self.abort_writer();
                return Err(err(e));
            }
            total += bytes.len() as u64;
            start = end;
        }
        Ok(total)
    }

    /// Writing handles commit on `close()`/context exit, so `flush()` is not
    /// a silent no-op: calling it on a writer raises NotImplementedError.
    fn flush(&mut self) -> PyResult<()> {
        if self.writer.is_some() {
            return Err(PyNotImplementedError::new_err(
                "flush() is not supported for streaming writers; call close() or exit the with block to commit",
            ));
        }
        Ok(())
    }

    #[pyo3(signature = (offset, whence=0))]
    fn seek(&mut self, offset: i64, whence: u8) -> PyResult<u64> {
        if self.writer.is_some() {
            return Err(PyRuntimeError::new_err("cannot seek a file open for writing"));
        }
        let base = match whence {
            0 => 0i64,
            1 => self.pos as i64,
            2 => self.size as i64,
            _ => return Err(PyRuntimeError::new_err("seek: whence must be 0, 1 or 2")),
        };
        let want = base.saturating_add(offset);
        if want < 0 {
            return Err(PyRuntimeError::new_err("seek: negative position"));
        }
        self.pos = want as u64;
        Ok(self.pos)
    }

    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__(&mut self) -> PyResult<Option<Vec<u8>>> {
        match self.read_chunk(1 << 20) {
            Ok(v) => Ok(v),
            Err(e) => Err(err(e)),
        }
    }

    fn __enter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    #[pyo3(signature = (_t=None, _v=None, _tb=None))]
    fn __exit__(
        &mut self,
        _t: Option<&Bound<'_, PyAny>>,
        _v: Option<&Bound<'_, PyAny>>,
        _tb: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<bool> {
        if let Some(st) = self.writer.take() {
            if _t.is_some() {
                self.fs.abort_write(st);
            } else {
                self.fs.finish_write(st).map_err(err)?;
            }
        }
        self.pos = self.size;
        Ok(false)
    }

    fn close(&mut self) -> PyResult<()> {
        if let Some(st) = self.writer.take() {
            self.fs.finish_write(st).map_err(err)?;
            self.size = self.pos;
        } else {
            self.pos = self.size;
        }
        Ok(())
    }

    fn __repr__(&self) -> String {
        if self.writer.is_some() {
            format!(
                "<File {:?} mode='wb' pos={} pending={} (commit on close)>",
                self.path, self.pos, self.pos
            )
        } else {
            format!("<File {:?} pos={} size={}>", self.path, self.pos, self.size)
        }
    }
}

/// Chunk iterator returned by `Filesystem.stream()` / `File.chunks()`.
#[pyclass(module = "qemu_fs")]
pub struct FileChunks {
    fs: Arc<FsKind>,
    path: String,
    pos: u64,
    size: u64,
    chunk: usize,
}

#[pymethods]
impl FileChunks {
    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__(&mut self) -> PyResult<Option<Vec<u8>>> {
        if self.pos >= self.size {
            return Ok(None);
        }
        let take = ((self.size - self.pos) as usize).min(self.chunk);
        match self.fs.read_range(&self.path, self.pos, take, false) {
            Ok(data) if !data.is_empty() => {
                self.pos += data.len() as u64;
                Ok(Some(data))
            }
            Ok(_) => {
                self.pos = self.size;
                Ok(None)
            }
            Err(e) => Err(err(e)),
        }
    }
}

#[pyclass(module = "qemu_fs")]
pub struct Filesystem {
    #[pyo3(get)]
    pub kind_name: String,
    fs: std::sync::Arc<FsKind>,
}

#[pymethods]
impl Filesystem {
    fn __repr__(&self) -> String {
        format!("<Filesystem {}>", self.kind_name)
    }

    /// Filesystem superblock / boot sector metadata.
    fn info(&self, py: Python) -> PyResult<Py<PyDict>> {
        let d = PyDict::new(py);
        for (k, v) in self.fs.info() {
            d.set_item(k, v)?;
        }
        Ok(d.unbind())
    }

    /// List a directory.
    #[pyo3(signature = (path=None))]
    fn ls(&self, path: Option<&str>) -> PyResult<Vec<Entry>> {
        let p = path.unwrap_or("/");
        let v = self.fs.list(p).map_err(err)?;
        Ok(v.into_iter().map(Entry::from).collect())
    }

    #[pyo3(signature = (path=None))]
    fn list(&self, path: Option<&str>) -> PyResult<Vec<Entry>> {
        self.ls(path)
    }

    #[pyo3(signature = (path, follow=false))]
    fn stat(&self, path: &str, follow: bool) -> PyResult<Entry> {
        Ok(self.fs.stat_follow(path, follow).map_err(err)?.into())
    }

    /// Read the target of a symbolic link.
    fn readlink(&self, path: &str) -> PyResult<String> {
        self.fs.readlink(path).map_err(err)
    }

    fn exists(&self, path: &str) -> bool {
        self.fs.stat(path).is_ok()
    }

    /// Read a regular file (follows symlinks by default).
    #[pyo3(signature = (path, follow=true))]
    fn read_file(&self, path: &str, follow: bool) -> PyResult<Vec<u8>> {
        self.fs.read_file_follow(path, follow).map_err(err)
    }

    /// Read `length` bytes at `offset` without loading the whole file. Only the
    /// covering blocks are fetched, so this is the OOM-safe way to look at a
    /// multi-GB file.
    #[pyo3(signature = (path, offset, length, follow=true))]
    fn read_range(&self, path: &str, offset: u64, length: usize, follow: bool) -> PyResult<Vec<u8>> {
        self.fs.read_range(path, offset, length, follow).map_err(err)
    }

    /// Open a file as a streaming reader (`mode="r"`/`"rb"` or omitted) or
    /// streaming writer (`mode="wb"`/`"w"`). The legacy positional bool
    /// `open(path, False)` still means `follow=False`. Readers use `read(n)` /
    /// `chunks(n)`; writers use `write(data)` and commit on `close()`.
    #[pyo3(signature = (path, mode=None, follow=true))]
    fn open(
        &self,
        path: &str,
        mode: Option<&Bound<'_, PyAny>>,
        mut follow: bool,
    ) -> PyResult<File> {
        let mut write_mode = false;
        if let Some(m) = mode {
            if let Ok(b) = m.extract::<bool>() {
                follow = b;
            } else if let Ok(s) = m.extract::<String>() {
                match s.as_str() {
                    "r" | "rb" => {}
                    "w" | "wb" => write_mode = true,
                    _ => {
                        return Err(PyValueError::new_err(format!(
                            "unsupported mode {s:?}; use \"rb\" or \"wb\""
                        )))
                    }
                }
            } else {
                return Err(PyValueError::new_err(
                    "mode must be \"rb\", \"wb\", or a bool (legacy follow flag)",
                ));
            }
        }
        if write_mode {
            let st = self.fs.begin_write_state(path, None, None).map_err(err)?;
            return Ok(File {
                fs: self.fs.clone(),
                path: path.to_string(),
                pos: 0,
                size: 0,
                writer: Some(st),
            });
        }
        let real = self.fs.resolve(path, follow).map_err(err)?;
        let st = self.fs.stat(&real).map_err(err)?;
        if st.is_dir {
            return Err(err(io::Error::new(format!("{path} is a directory"))));
        }
        Ok(File {
            fs: self.fs.clone(),
            path: real,
            pos: 0,
            size: st.size,
            writer: None,
        })
    }

    /// Iterate a file in `chunk_size` blocks; equivalent to `open(path).chunks()`.
    #[pyo3(signature = (path, chunk_size=1048576, follow=true))]
    fn stream(&self, path: &str, chunk_size: usize, follow: bool) -> PyResult<FileChunks> {
        let f = self.open(path, None, follow)?;
        Ok(FileChunks {
            fs: f.fs.clone(),
            path: f.path.clone(),
            pos: f.pos,
            size: f.size,
            chunk: chunk_size.max(1),
        })
    }

    /// Read a text file. `encoding` is any Python codec name (default UTF-8);
    /// decoding is strict, so invalid bytes raise UnicodeDecodeError instead
    /// of being silently replaced.
    #[pyo3(signature = (path, encoding=None, follow=true))]
    fn read_text(
        &self,
        py: Python<'_>,
        path: &str,
        encoding: Option<&str>,
        follow: bool,
    ) -> PyResult<String> {
        let data = self.fs.read_file_follow(path, follow).map_err(err)?;
        let dec = py.import("codecs")?.getattr("decode")?;
        dec.call1((
            PyBytes::new(py, &data),
            encoding.unwrap_or("utf-8"),
            "strict",
        ))?
        .extract::<String>()
    }

    /// List the data streams of a file: `[("", 1234), ("Zone.Identifier", 26)]`.
    fn streams(&self, path: &str) -> PyResult<Vec<(String, u64)>> {
        self.fs.streams(path).map_err(err)
    }

    /// Read one data stream (empty name reads the default stream).
    fn read_stream(&self, path: &str, name: &str) -> PyResult<Vec<u8>> {
        self.fs.read_stream(path, name).map_err(err)
    }

    /// Write one data stream (empty name overwrites the default stream).
    /// Named alternate data streams require NTFS.
    fn write_stream(&self, path: &str, name: &str, data: &Bound<'_, PyAny>) -> PyResult<()> {
        let bytes = bytes_arg(data)?;
        self.fs.write_stream(path, name, &bytes).map_err(err)
    }

    /// Delete one named alternate data stream (NTFS only).
    fn delete_stream(&self, path: &str, name: &str) -> PyResult<()> {
        self.fs.delete_stream(path, name).map_err(err)
    }

    /// Truncate or extend one stream (empty name = the default stream).
    fn truncate_stream(&self, path: &str, name: &str, size: u64) -> PyResult<()> {
        self.fs.truncate_stream(path, name, size).map_err(err)
    }

    /// Target of a symlink / NTFS reparse point, or None.
    fn read_link(&self, path: &str) -> PyResult<Option<String>> {
        self.fs.read_link(path).map_err(err)
    }

    /// True when the volume is opened read-write. Use `.capabilities()` /
    /// `.supports(op)` for per-operation support (for example NTFS accepts
    /// `mtime` but has no POSIX chmod).
    fn writable(&self) -> bool {
        self.fs.writable()
    }

    /// Extended attribute names on `path` (`["security.selinux"]`).
    /// ext2/3/4 and NTFS (read/write), SquashFS and APFS (read-only);
    /// other formats raise RuntimeError.
    fn listxattr(&self, path: &str) -> PyResult<Vec<String>> {
        self.fs.list_xattr(path).map_err(err)
    }

    #[pyo3(signature = (path, name))]
    /// Value of one extended attribute.
    fn getxattr(&self, py: Python<'_>, path: &str, name: &str) -> PyResult<Py<PyBytes>> {
        let v = self.fs.get_xattr(path, name).map_err(err)?;
        Ok(PyBytes::new(py, &v).unbind())
    }

    #[pyo3(signature = (path, name, value))]
    /// Set (or replace) an extended attribute. On ext4 this allocates or
    /// replaces an external xattr block when the attributes no longer fit in
    /// the inode; on NTFS it stores `$EA_INFORMATION`/`$EA` (non-resident
    /// `$EA` when needed).
    fn setxattr(&self, path: &str, name: &str, value: &[u8]) -> PyResult<()> {
        self.fs.set_xattr(path, name, value).map_err(err)
    }

    #[pyo3(signature = (path, name))]
    /// Remove one extended attribute.
    fn removexattr(&self, path: &str, name: &str) -> PyResult<()> {
        self.fs.remove_xattr(path, name).map_err(err)
    }

    /// Create a symbolic link at `path` pointing at `target`.  ext creates a
    /// fast/extent symlink; NTFS writes an IO_REPARSE_TAG_SYMLINK reparse
    /// point. FAT and read-only filesystems reject it.
    #[pyo3(signature = (path, target, mode=None, mtime=None))]
    fn symlink(&self, path: &str, target: &str, mode: Option<u16>, mtime: Option<u32>) -> PyResult<()> {
        self.fs.symlink_with(path, target, mode, mtime).map_err(err)
    }

    /// Create a hard link: `dst` becomes another name for `src`.
    #[pyo3(signature = (src, dst))]
    fn link(&self, src: &str, dst: &str) -> PyResult<()> {
        self.fs.link(src, dst).map_err(err)
    }

    /// Per-operation support map, e.g. `{"read": True, "create": True,
    /// "remove": False, ...}`.
    fn capabilities(&self, py: Python) -> PyResult<Py<PyDict>> {
        let d = PyDict::new(py);
        for (name, ok) in self.fs.capabilities() {
            d.set_item(name, ok)?;
        }
        d.set_item("open_writable", self.fs.writable())?;
        Ok(d.unbind())
    }

    /// True when the named operation is supported by this filesystem.
    fn supports(&self, op: &str) -> bool {
        self.fs.supports(op)
    }

    /// Create (or overwrite) a regular file. `mode` is the POSIX permission
    /// bits to store (e.g. 0o755); ext, EROFS and ISO 9660 persist it, NTFS
    /// has no POSIX mode bits, and FAT ignores both mode and mtime.
    #[pyo3(signature = (path, data=None, mode=None, mtime=None))]
    fn create(
        &self,
        path: &str,
        data: Option<&Bound<'_, PyAny>>,
        mode: Option<u16>,
        mtime: Option<u32>,
    ) -> PyResult<()> {
        let bytes = match data {
            Some(obj) => bytes_arg(obj)?,
            None => Vec::new(),
        };
        self.fs.create_with(path, &bytes, mode, mtime).map_err(err)
    }

    /// Create a directory. `mode` is the POSIX permission bits to store.
    /// `parents=True` creates missing parent directories like `mkdir -p`.
    #[pyo3(signature = (path, mode=None, mtime=None, parents=false))]
    fn mkdir(
        &self,
        path: &str,
        mode: Option<u16>,
        mtime: Option<u32>,
        parents: bool,
    ) -> PyResult<()> {
        if parents {
            self.fs.mkdir_all(path, mode, mtime).map_err(err)
        } else {
            self.fs.mkdir_with(path, mode, mtime).map_err(err)
        }
    }

    /// Rename or move a file/directory. Supports overwrite semantics where
    /// the filesystem provides them (ext4, NTFS, EROFS, ISO 9660).
    fn rename(&self, src: &str, dst: &str) -> PyResult<()> {
        self.fs.rename(src, dst).map_err(err)
    }

    /// Truncate or extend a regular file (ext4, NTFS, EROFS, ISO 9660;
    /// sparse on grow for ext4/NTFS).
    fn truncate(&self, path: &str, size: u64) -> PyResult<()> {
        self.fs.truncate(path, size).map_err(err)
    }

    /// Set permission bits and/or mtime.  `mode` accepts rwx bits such as
    /// 0o755 (ext4, EROFS, ISO 9660); `mtime` in Unix seconds persists on
    /// ext4, NTFS, EROFS and ISO 9660.
    #[pyo3(signature = (path, mode=None, mtime=None))]
    fn set_meta(&self, path: &str, mode: Option<u16>, mtime: Option<u32>) -> PyResult<()> {
        self.fs.set_meta(path, mode, mtime).map_err(err)
    }

    /// Change POSIX permission bits (ext4, EROFS and ISO 9660; a no-op on
    /// FAT/NTFS, which have no POSIX mode bits).
    fn chmod(&self, path: &str, mode: u16) -> PyResult<()> {
        self.fs.chmod(path, mode).map_err(err)
    }

    /// Remove a file or an empty directory.
    fn remove(&self, path: &str) -> PyResult<()> {
        self.fs.remove(path).map_err(err)
    }

    fn unlink(&self, path: &str) -> PyResult<()> {
        self.fs.remove(path).map_err(err)
    }

    /// Overwrite a file with new contents (and optionally its mode).
    #[pyo3(signature = (path, data, mode=None, mtime=None))]
    fn write_file(
        &self,
        path: &str,
        data: &Bound<'_, PyAny>,
        mode: Option<u16>,
        mtime: Option<u32>,
    ) -> PyResult<()> {
        let bytes = bytes_arg(data)?;
        self.fs.create_with(path, &bytes, mode, mtime).map_err(err)
    }

    /// Convenience: write a UTF-8 string.
    fn write_text(&self, path: &str, text: &str) -> PyResult<()> {
        self.fs.write_file(path, text.as_bytes()).map_err(err)
    }

    /// Dump the whole tree into a host directory. Returns the file and
    /// symlink count; directories are created but not counted.
    ///
    /// By default this never overwrites an existing path, never follows a
    /// symlink inside `dest`, and rejects symlinks from the image. Pass
    /// `overwrite=True` for regular files and `allow_symlinks=True` only for
    /// safe relative symlink targets. `allow_absolute_symlinks=True` keeps
    /// absolute targets verbatim for chroot-style images; on a host they point
    /// outside `dest`.
    #[pyo3(signature = (dest, *, overwrite=false, allow_symlinks=false,
                       allow_absolute_symlinks=false, preserve=true))]
    fn extract(
        &self,
        dest: &str,
        overwrite: bool,
        allow_symlinks: bool,
        allow_absolute_symlinks: bool,
        preserve: bool,
    ) -> PyResult<usize> {
        self.fs
            .extract_with(
                std::path::Path::new(dest),
                overwrite,
                allow_symlinks,
                allow_absolute_symlinks,
                preserve,
            )
            .map_err(err)
    }

    /// Copy a host directory tree into the filesystem. Returns the file and
    /// symlink count; directories are created but not counted.
    ///
    /// `dest` places the tree under a directory of the image (default: the
    /// image root); missing destination directories are created automatically.
    /// `overwrite=True` merges existing directories and replaces existing
    /// files/symlinks; `skip_existing=True` merges directories and keeps
    /// existing files/symlinks.  Both default to False, which rejects any
    /// pre-existing destination entry before writing.
    #[pyo3(signature = (src, dest=None, overwrite=false, skip_existing=false))]
    fn import_tree(
        &self,
        src: &str,
        dest: Option<&str>,
        overwrite: bool,
        skip_existing: bool,
    ) -> PyResult<usize> {
        if overwrite && skip_existing {
            return Err(PyValueError::new_err(
                "import_tree(): overwrite=True and skip_existing=True are mutually exclusive",
            ));
        }
        let base = dest.unwrap_or("");
        self.fs
            .import_tree_to_opts(std::path::Path::new(src), base, overwrite, skip_existing)
            .map_err(err)
    }

    /// Recursively walk a directory tree.
    #[pyo3(signature = (path=None, max_depth=None))]
    fn walk(&self, path: Option<&str>, max_depth: Option<usize>) -> PyResult<Vec<Entry>> {
        let p = path.unwrap_or("/");
        let d = max_depth.unwrap_or(2);
        if d == 0 || d > 32 {
            return Err(PyRuntimeError::new_err(format!(
                "max_depth must be between 1 and 32 (got {d}); refusing to clamp silently"
            )));
        }
        let v = self.fs.walk(p, d).map_err(err)?;
        Ok(v.into_iter().map(Entry::from).collect())
    }
}

fn format_opts(label: Option<&str>, block_size: Option<u32>, fat_bits: Option<u32>) -> mkfs_impl::FormatOptions {
    mkfs_impl::FormatOptions {
        label: label.unwrap_or("QEMUFS").to_string(),
        block_size: block_size.unwrap_or(4096),
        fat_bits,
        uuid: None,
    }
}

fn occupied_fs(dev: &Arc<dyn BlockDevice>) -> Option<String> {
    let parts = partition::parse(dev);
    if !parts.is_empty() {
        return Some(format!("partition table ({} partitions)", parts.len()));
    }
    if let Ok(k) = fs::detect(dev.clone()) {
        return Some(k.kind().to_string());
    }
    let mut head = [0u8; 4096];
    if dev.read_at(&mut head, 0).is_ok() && head.iter().any(|&b| b != 0) {
        return Some("non-zero data".to_string());
    }
    None
}

#[pyclass(module = "qemu_fs")]
pub struct Image {
    dev: Arc<dyn BlockDevice>,
    path: String,
    format: String,
}

#[pymethods]
impl Image {
    fn __repr__(&self) -> String {
        format!(
            "<Image {} format={} size={}>",
            self.path, self.format, self.dev.size()
        )
    }

    #[getter]
    fn size(&self) -> u64 {
        self.dev.size()
    }

    #[getter]
    fn format(&self) -> String {
        self.format.clone()
    }

    #[getter]
    fn path(&self) -> String {
        self.path.clone()
    }

    /// Format specific metadata as a dict.
    fn info(&self, py: Python) -> PyResult<Py<PyDict>> {
        let d = PyDict::new(py);
        d.set_item("format", &self.format)?;
        d.set_item("size", self.dev.size())?;
        let extra = PyDict::new(py);
        for (k, v) in self.dev.describe() {
            extra.set_item(k, v)?;
        }
        d.set_item("details", extra)?;
        Ok(d.unbind())
    }

    /// Read `size` bytes at `offset`. Reads that extend past the end of the
    /// image raise RuntimeError unless `allow_past_eof=True` is passed.
    #[pyo3(signature = (offset, size, *, allow_past_eof=false))]
    fn read(&self, offset: u64, size: usize, allow_past_eof: bool) -> PyResult<Vec<u8>> {
        let end = offset
            .checked_add(size as u64)
            .ok_or_else(|| PyRuntimeError::new_err("read range overflows u64"))?;
        if !allow_past_eof && end > self.dev.size() {
            return Err(PyRuntimeError::new_err(format!(
                "read of {size} bytes at {offset} ends at {end}, past the image size {}; \
                 pass allow_past_eof=True to zero-pad instead",
                self.dev.size()
            )));
        }
        let mut v = vec![0u8; size];
        self.dev.read_at(&mut v, offset).map_err(err)?;
        Ok(v)
    }

    /// Write `data` at `offset` (the image must be opened writable).
    fn write(&self, offset: u64, data: Vec<u8>) -> PyResult<()> {
        self.dev.write_at(&data, offset).map_err(err)?;
        Ok(())
    }

    /// Read a 512-byte sector range. Sectors past EOF raise RuntimeError;
    /// zero padding is never implicit.
    #[pyo3(signature = (sector, count=None))]
    fn read_sector(&self, sector: u64, count: Option<u64>) -> PyResult<Vec<u8>> {
        let n = count.unwrap_or(1);
        self.read(sector * 512, (n * 512) as usize, false)
    }

    fn partitions(&self) -> Vec<Partition> {
        partition::parse(&self.dev)
            .into_iter()
            .map(|p| Partition {
                index: p.index,
                scheme: p.scheme.to_string(),
                kind: p.kind,
                label: p.label,
                start: p.start,
                length: p.length,
                bootable: p.bootable,
                uuid: p.uuid,
                parent: self.dev.clone(),
            })
            .collect()
    }

    /// Scan for LVM2 physical volumes (on the whole image or on MBR/GPT
    /// partitions) and return their logical volumes.
    fn logical_volumes(&self) -> PyResult<Vec<LvmVolume>> {
        let vols = lvm::scan(&self.dev).map_err(err)?;
        Ok(vols
            .into_iter()
            .map(|inner| LvmVolume {
                vg: inner.vg.clone(),
                name: inner.name.clone(),
                uuid: inner.uuid.clone(),
                size: inner.size,
                status: inner.status.clone(),
                available: inner.available(),
                reason: inner.reason().map(|s| s.to_string()),
                inner,
            })
            .collect())
    }

    /// Alias for `logical_volumes()`.
    fn lvm_volumes(&self) -> PyResult<Vec<LvmVolume>> {
        self.logical_volumes()
    }

    /// Scan Android dynamic-partition LP metadata and return its logical
    /// partitions. `slot=None` uses the first valid metadata slot (normally
    /// slot 0); pass slot=0/1 to select explicitly.
    #[pyo3(signature = (slot=None))]
    fn super_partitions(&self, slot: Option<u32>) -> PyResult<Vec<SuperPartition>> {
        let parts = android_super::scan(&self.dev, slot).map_err(err)?;
        Ok(parts
            .into_iter()
            .map(|inner| SuperPartition {
                name: inner.name.clone(),
                group: inner.group.clone(),
                slot: inner.slot,
                attributes: inner.attributes,
                size: inner.size,
                readonly: inner.readonly,
                disabled: inner.disabled,
                available: inner.available,
                reason: inner.reason.clone(),
                inner,
            })
            .collect())
    }

    /// Open a filesystem. With no argument, the whole image is used when it
    /// holds a filesystem directly; otherwise exactly one partition with a
    /// recognisable filesystem is selected. Several candidates raise an
    /// error instead of silently picking the first one - pass partition=N.
    ///
    /// Journal replay on a read-only image is done on a temporary copy by
    /// default; the original file is never modified.
    #[pyo3(signature = (partition=None, replay=false, force=false, replay_copy=true, *, super_partition=None, super_slot=None))]
    fn filesystem(
        &self,
        partition: Option<usize>,
        replay: bool,
        force: bool,
        replay_copy: bool,
        super_partition: Option<&str>,
        super_slot: Option<u32>,
    ) -> PyResult<Filesystem> {
        let opts = qemu_fs_ext_opts(replay, force);
        if partition.is_some() && (super_partition.is_some() || super_slot.is_some()) {
            return Err(PyRuntimeError::new_err(
                "partition= cannot be combined with super_partition=/super_slot=",
            ));
        }
        if (replay || force) && (super_partition.is_some() || super_slot.is_some()) {
            return Err(super_replay_err());
        }
        if (replay || force) && !self.dev.writable() {
            if self.format == "android_sparse" || self.format == "android_super" {
                let is_super = android_super::scan(&self.dev, None)
                    .map(|p| !p.is_empty())
                    .unwrap_or(false);
                if is_super {
                    return Err(super_replay_err());
                }
                return Err(PyRuntimeError::new_err(
                    "journal replay/force is not supported inside read-only Android sparse/super images",
                ));
            }
            // Reject raw/wrapped super images before replay_on_copy makes a
            // full temporary copy of a possibly huge image.
            if !android_super::scan(&self.dev, None).map_err(err)?.is_empty() {
                return Err(super_replay_err());
            }
            if !replay_copy {
                return Err(PyRuntimeError::new_err(
                    "image opened read-only; replay would modify it. Use replay_copy=True (default) \
                     to replay on a temporary copy, or open(path, writable=True) after making a backup",
                ));
            }
            return replay_on_copy(&self.path, &self.format, partition, opts);
        }
        if super_partition.is_some() || super_slot.is_some() {
            return fs_from_super(self.dev.clone(), super_partition, super_slot, opts);
        }
        fs_from_dev(self.dev.clone(), partition, opts)
    }

    /// Return this image as a slice (useful for partitions/extents).
    fn slice(&self, offset: u64, length: u64) -> Image {
        Image {
            dev: Arc::new(SubDevice::new(self.dev.clone(), offset, length, "slice")),
            path: format!("{}@{}", self.path, offset),
            format: "slice".into(),
        }
    }

    /// Format the whole image as ext4, FAT, EROFS or ISO 9660. Destructive: an existing
    /// filesystem or partition table must be acknowledged with force=True.
    #[pyo3(signature = (fstype="ext4", *, label=None, block_size=None, fat_bits=None, force=false))]
    fn format_fs(
        &self,
        fstype: &str,
        label: Option<&str>,
        block_size: Option<u32>,
        fat_bits: Option<u32>,
        force: bool,
    ) -> PyResult<Filesystem> {
        if !self.dev.writable() {
            return Err(PyRuntimeError::new_err(
                "format_fs requires an image opened with writable=True",
            ));
        }
        if let Some(what) = occupied_fs(&self.dev) {
            if !force {
                return Err(PyRuntimeError::new_err(format!(
                    "image already contains {what}; pass force=True to overwrite it"
                )));
            }
        }
        let opts = format_opts(label, block_size, fat_bits);
        mkfs_impl::format(self.dev.as_ref(), fstype, &opts).map_err(err)?;
        fs_from_dev(self.dev.clone(), None, ExtOpenOptions::default())
    }

    /// Raw bytes of the underlying device.
    fn read_all(&self) -> PyResult<Vec<u8>> {
        let size = self.dev.size() as usize;
        if size > 1 << 30 {
            return Err(PyRuntimeError::new_err(
                "image larger than 1 GiB; use read(offset, size)",
            ));
        }
        self.read(0, size, false)
    }
}

fn fs_from_dev(
    dev: Arc<dyn BlockDevice>,
    partition: Option<usize>,
    opts: ExtOpenOptions,
) -> PyResult<Filesystem> {
    if let Some(idx) = partition {
        let parts = partition::parse(&dev);
        let p = parts
            .into_iter()
            .find(|p| p.index == idx)
            .ok_or_else(|| PyRuntimeError::new_err(format!(
                "partition {idx} not found; partitions are numbered from 1"
            )))?;
        let sub: Arc<dyn BlockDevice> = Arc::new(SubDevice::new(
            dev.clone(),
            p.start,
            p.length,
            format!("partition{idx}"),
        ));
        let k = fs::detect_with(sub, opts).map_err(err)?;
        return Ok(Filesystem { kind_name: k.kind().to_string(), fs: std::sync::Arc::new(k) });
    }
    let mut found: Vec<(usize, FsKind)> = Vec::new();
    for p in partition::parse(&dev) {
        let sub: Arc<dyn BlockDevice> =
            Arc::new(SubDevice::new(dev.clone(), p.start, p.length, "partition"));
        if let Ok(k) = fs::detect_with(sub, opts) {
            found.push((p.index, k));
        }
    }
    if found.len() > 1 {
        let list = found
            .iter()
            .map(|(i, k)| format!("partition {i}: {}", k.kind()))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(PyRuntimeError::new_err(format!(
            "multiple filesystems found ({list}); pass partition=N in Python or --partition N in the CLI to choose one explicitly"
        )));
    }
    if let Some((_, k)) = found.pop() {
        return Ok(Filesystem { kind_name: k.kind().to_string(), fs: std::sync::Arc::new(k) });
    }
    // Android dynamic-partition super images have no MBR/GPT at offset 0.
    // Auto-select when exactly one logical partition carries a supported
    // filesystem; otherwise tell the caller to choose super_partition=.
    let super_parts = android_super::scan(&dev, None).map_err(err)?;
    if !super_parts.is_empty() {
        if opts.replay_journal || opts.force {
            return Err(super_replay_err());
        }
        let mut fs_found: Vec<(String, FsKind)> = Vec::new();
        for sp in &super_parts {
            if let Ok(pdev) = sp.device() {
                if let Ok(k) = fs::detect_with(pdev, opts) {
                    fs_found.push((sp.name.clone(), k));
                }
            }
        }
        if fs_found.len() == 1 {
            let (_, k) = fs_found.pop().unwrap();
            return Ok(Filesystem { kind_name: k.kind().to_string(), fs: std::sync::Arc::new(k) });
        }
        if fs_found.len() > 1 {
            let list = fs_found
                .iter()
                .map(|(n, k)| format!("{n}: {}", k.kind()))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(PyRuntimeError::new_err(format!(
                "multiple filesystems found in Android super image ({list}); \
                 choose one explicitly with super_partition='NAME' in Python or --super-partition NAME in the CLI"
            )));
        }
    }
    let k = fs::detect_with(dev, opts).map_err(err)?;
    Ok(Filesystem { kind_name: k.kind().to_string(), fs: std::sync::Arc::new(k) })
}

fn fs_from_super(
    dev: Arc<dyn BlockDevice>,
    name: Option<&str>,
    slot: Option<u32>,
    opts: ExtOpenOptions,
) -> PyResult<Filesystem> {
    let parts = android_super::scan(&dev, slot).map_err(err)?;
    if parts.is_empty() {
        return Err(PyRuntimeError::new_err(
            "image contains no Android super LP metadata",
        ));
    }
    let slot_desc = match slot {
        Some(n) => format!("slot {n}"),
        None => "the selected metadata slot".to_string(),
    };
    let name = match name {
        Some(n) => n,
        None => {
            let mut found: Vec<(String, FsKind)> = Vec::new();
            for sp in &parts {
                if let Ok(pdev) = sp.device() {
                    if let Ok(k) = fs::detect_with(pdev, opts) {
                        found.push((sp.name.clone(), k));
                    }
                }
            }
            if found.len() == 1 {
                let (_, k) = found.pop().unwrap();
                return Ok(Filesystem {
                    kind_name: k.kind().to_string(),
                    fs: std::sync::Arc::new(k),
                });
            }
            if found.len() > 1 {
                let list = found
                    .iter()
                    .map(|(n, k)| format!("{n}: {}", k.kind()))
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(PyRuntimeError::new_err(format!(
                    "multiple filesystems found in Android super metadata {slot_desc} ({list}); \
                     choose one explicitly with super_partition='NAME' in Python or --super-partition NAME in the CLI"
                )));
            }
            return Err(PyRuntimeError::new_err(format!(
                "no supported filesystem found in Android super metadata {slot_desc}; \
                 partitions: {}",
                parts
                    .iter()
                    .map(|p| p.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
    };
    let available = parts
        .iter()
        .map(|p| p.name.clone())
        .collect::<Vec<_>>()
        .join(", ");
    let sp = parts
        .into_iter()
        .find(|p| p.name == name)
        .ok_or_else(|| {
            PyRuntimeError::new_err(format!(
                "super partition '{name}' not found; available: {available}"
            ))
        })?;
    let pdev = sp.device().map_err(err)?;
    let k = fs::detect_with(pdev, opts).map_err(err)?;
    Ok(Filesystem { kind_name: k.kind().to_string(), fs: std::sync::Arc::new(k) })
}

/// Replay the journal on a temporary copy so a read-only image is never
/// touched. The copy is unlinked right after opening; the open file handle
/// keeps it alive for the lifetime of the returned filesystem.
fn replay_on_copy(
    path: &str,
    format: &str,
    partition: Option<usize>,
    opts: ExtOpenOptions,
) -> PyResult<Filesystem> {
    let src = std::path::Path::new(path);
    if !src.is_file() {
        return Err(PyRuntimeError::new_err(format!(
            "journal replay on a copy needs a real image file, got {path:?}; \
             open the image again with writable=True if you really want in-place replay"
        )));
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = std::env::temp_dir().join(format!(
        "qemu_fs_replay_{}_{}.img",
        std::process::id(),
        stamp
    ));
    std::fs::copy(src, &tmp).map_err(|e| {
        PyRuntimeError::new_err(format!("cannot create replay copy of {path}: {e}"))
    })?;
    let tmp_str = tmp
        .to_str()
        .ok_or_else(|| PyRuntimeError::new_err("cannot build a UTF-8 replay copy path"))?;
    let opened = crate::format::open_ext_opts(tmp_str, Some(format), true, false);
    let _ = std::fs::remove_file(&tmp);
    let dev = opened.map_err(|e| {
        PyRuntimeError::new_err(format!(
            "cannot open the replay copy of {path} writable (backing files are not copied): {e}"
        ))
    })?;
    fs_from_dev(dev, partition, opts)
}

#[pyfunction]
#[pyo3(signature = (path, fstype="ext4", *, size=None, label=None, block_size=None, fat_bits=None, force=false, backup=false))]
fn mkfs(
    path: &str,
    fstype: &str,
    size: Option<u64>,
    label: Option<&str>,
    block_size: Option<u32>,
    fat_bits: Option<u32>,
    force: bool,
    backup: bool,
) -> PyResult<Image> {
    let p = std::path::Path::new(path);
    let created = !p.exists();
    if created {
        let size = size.ok_or_else(|| {
            PyRuntimeError::new_err("mkfs needs size=<bytes> when creating a new raw image")
        })?;
        if size == 0 {
            return Err(PyRuntimeError::new_err("mkfs size must be greater than zero"));
        }
        let f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(p)
            .map_err(|e| PyRuntimeError::new_err(format!("cannot create {path}: {e}")))?;
        f.set_len(size)
            .map_err(|e| PyRuntimeError::new_err(format!("cannot size {path}: {e}")))?;
    } else if size.is_some() {
        return Err(PyRuntimeError::new_err(
            "mkfs size= is only used when creating a new raw image",
        ));
    }
    let fmt_name = if created {
        "raw".to_string()
    } else {
        format::probe(path)
            .map_err(err)?
            .first()
            .map(|x| x.format.to_string())
            .ok_or_else(|| PyRuntimeError::new_err("cannot detect image format"))?
    };
    let dev: Arc<dyn BlockDevice> =
        format::open_ext_opts(path, Some(&fmt_name), true, false).map_err(err)?;
    if !force {
        if let Some(what) = occupied_fs(&dev) {
            return Err(PyRuntimeError::new_err(format!(
                "image already contains {what}; pass force=True to overwrite it"
            )));
        }
    }
    let dev: Arc<dyn BlockDevice> = if backup {
        Arc::new(BackupDevice::new(dev, std::path::PathBuf::from(path)))
    } else {
        dev
    };
    let opts = format_opts(label, block_size, fat_bits);
    mkfs_impl::format(dev.as_ref(), fstype, &opts).map_err(err)?;
    Ok(Image { dev, path: path.to_string(), format: fmt_name })
}

#[pyfunction]
#[pyo3(signature = (path, format=None, *, writable=false, allow_backing=false, backup=false))]
fn open(
    path: &str,
    format: Option<&str>,
    writable: bool,
    allow_backing: bool,
    backup: bool,
) -> PyResult<Image> {
    let fmt_name = match format {
        Some(f) if f != "auto" => f.to_string(),
        _ => {
            let p = format::probe(path).map_err(err)?;
            p.first()
                .map(|x| x.format.to_string())
                .ok_or_else(|| PyRuntimeError::new_err("cannot detect image format"))?
        }
    };
    if backup && !writable {
        return Err(PyRuntimeError::new_err(
            "backup=True requires writable=True; otherwise no backup would be created",
        ));
    }
    let dev: Arc<dyn BlockDevice> =
        format::open_ext_opts(path, Some(&fmt_name), writable, allow_backing).map_err(err)?;
    let dev: Arc<dyn BlockDevice> = if backup {
        Arc::new(BackupDevice::new(dev, std::path::PathBuf::from(path)))
    } else {
        dev
    };
    Ok(Image {
        dev,
        path: path.to_string(),
        format: fmt_name,
    })
}

#[pyfunction]
fn probe(path: &str, py: Python) -> PyResult<Py<PyList>> {
    let res = format::probe(path).map_err(err)?;
    let out = PyList::empty(py);
    for r in res {
        let d = PyDict::new(py);
        d.set_item("format", r.format)?;
        d.set_item("confidence", r.confidence)?;
        out.append(d)?;
    }
    Ok(out.unbind())
}

#[pyfunction]
fn supported_formats() -> Vec<&'static str> {
    format::FORMATS.to_vec()
}

#[pyfunction]
fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Wrap a bytes-like object as a read-only raw image (no format probing).
/// Used by the Atheris harness and by tests; corrupt input must raise, not
/// abort the interpreter.
#[pyfunction]
fn open_memory(data: &Bound<'_, PyAny>) -> PyResult<Image> {
    let bytes = bytes_arg(data)?;
    Ok(Image {
        dev: Arc::new(crate::io::MemDevice::new(bytes)),
        path: "<memory>".into(),
        format: "raw".into(),
    })
}

#[pymodule]
fn qemu_fs(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<Image>()?;
    m.add_class::<Partition>()?;
    m.add_class::<LvmVolume>()?;
    m.add_class::<SuperPartition>()?;
    m.add_class::<Filesystem>()?;
    m.add_class::<Entry>()?;
    m.add_class::<File>()?;
    m.add_class::<FileChunks>()?;
    m.add_function(wrap_pyfunction!(open, m)?)?;
    m.add_function(wrap_pyfunction!(open_memory, m)?)?;
    m.add_function(wrap_pyfunction!(mkfs, m)?)?;
    m.add_function(wrap_pyfunction!(probe, m)?)?;
    m.add_function(wrap_pyfunction!(supported_formats, m)?)?;
    m.add_function(wrap_pyfunction!(version, m)?)?;
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    Ok(())
}
