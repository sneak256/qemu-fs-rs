// SPDX-License-Identifier: GPL-2.0-or-later
//! qemu-fs — pure-Rust readers for QEMU's block-layer disk image formats,
//! with optional Python bindings (PyO3).
//!
//! ```no_run
//! let img = qemu_fs::format::open("disk.qcow2", None).unwrap();
//! println!("{} bytes, format {}", img.size(), img.format_name());
//! ```

pub mod android_super;
pub mod format;
#[doc(hidden)]
pub mod fuzz;
pub mod fs;
pub mod io;
pub mod lvm;
pub mod partition;

#[cfg(feature = "pyo3")]
mod py;

pub use io::{BlockDevice, Error, Result};
pub use partition::Partition;

/// Version of the ported format set, aligned with the QEMU tree used as the
/// reference implementation (see `docs/qemu-mapping.md`).
pub const QEMU_REFERENCE: &str = "qemu master (block/*.c)";

pub fn supported_formats() -> &'static [&'static str] {
    format::FORMATS
}
