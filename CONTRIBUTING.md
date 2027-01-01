# Contributing

Thanks for taking the time to improve qemu-fs. Bug reports, reproduction
images, format documentation, and pull requests are all welcome.

## Before opening an issue

- Search existing issues first.
- Check [docs/limitations.md](docs/limitations.md) for known constraints
  (for example: EROFS/ISO rewrites are full-image rebuilds, ISO rewrites drop
  El Torito/UDF/isohybrid metadata, and writes are not crash-consistent).
- Reduce large or private images to a minimal synthetic reproducer. Never post
  credentials, personal data, or licensed disk images.

## Development setup

Requirements: Rust 1.88+, Python 3.8+, and a C toolchain (the xz and zstd
bindings compile bundled C sources). Linux is the primary test platform.

```bash
# Debian/Ubuntu packages used by the test suite and external cross-checks
sudo apt-get install -y --no-install-recommends \
  build-essential pkg-config \
  e2fsprogs dosfstools mtools exfatprogs ntfs-3g squashfs-tools \
  erofs-utils xorriso qemu-utils

python3 -m venv .venv
. .venv/bin/activate
python -m pip install --upgrade pip maturin pycdlib

# Build and install the extension
python -m maturin develop --release

# Build and install the separate CLI package
python -m pip install --no-deps ./cli

# Build the Rust CLI binary used by some CLI tests
cargo build --release --locked --bin qemu-fs
```

Without a virtualenv, `python -m maturin build --release --out target/wheels`
followed by `python -m pip install target/wheels/*.whl` does the same thing.

## Running tests

```bash
python3 tests/make_images.py
python3 tests/make_android.py

cargo check --all-targets --locked
cargo test --release --locked
python3 tests/test_all.py
python3 tests/test_external.py --require-tools
```

`tests/test_external.py` checks qcow2 + ext4 writes with `qemu-img check`,
EROFS writes with `fsck.erofs`, and ISO 9660 writes with `xorriso`. CI runs the
same commands with `--require-tools`, so a missing external tool fails the job
instead of silently skipping it.

Optional format checks use tools that may not be installed everywhere:
`fsck.fat`, `e2fsck`, `mkntfs`/`ntfscp`/`ntfsfix`/`ntfsls`/`ntfscat`/`ntfsinfo`,
`mkfs.exfat`, `mksquashfs`, `pycdlib`, `mkfs.erofs`, and `debugfs`. Install them
to exercise the corresponding cross-checks.

## Pull requests

- Keep changes focused and include a regression test for behavior changes.
- New parsers must reject malformed input with an error, never a panic,
  out-of-bounds read, or unbounded allocation. Add a seed/coverage entry in
  `tests/fuzz_malformed.rs` when adding a format or field.
- If capabilities or limitations change, update `README.md`,
  `README.zh-CN.md`, `docs/limitations.md`, `docs/limitations.zh-CN.md`, and
  `CHANGELOG.md` together.
- Do not claim tool compatibility that was not actually exercised; say which
  external tool/version and command validated it.
- Ported QEMU code must retain its SPDX header and be reflected in `NOTICE`.
- Do not commit generated images, wheels, or `target/` artifacts.

## Security

Please report security issues privately as described in [SECURITY.md](SECURITY.md),
not in a public issue.
