#!/usr/bin/env python3
"""Atheris harness for qemu-fs.

    pip install atheris qemu_fs
    python fuzz/atheris_qemu_fs.py fuzz/corpus

`open_memory` wraps the bytes in a read-only block device, so the fuzzer
exercises the same parser code paths as a real image without touching disk.
"""
import sys

import atheris


def test_one_input(data: bytes) -> None:
    import qemu_fs

    try:
        img = qemu_fs.open_memory(data)
        img.partitions()
        fs = img.filesystem()
        stack = [("/", 0)]
        seen = 0
        while stack:
            path, depth = stack.pop()
            entries = fs.list(path)[:64]
            for e in entries:
                if seen >= 128:
                    break
                seen += 1
                if e.is_dir:
                    if depth < 2:
                        stack.append((e.path, depth + 1))
                    continue
                fs.stat(e.path)
                fs.read_range(e.path, 0, 4096)
                fs.read_range(e.path, max(e.size - 8, 0), 32)
                if e.size <= 1 << 20:
                    fs.read_file(e.path)
                for name in fs.list_xattr(e.path)[:8]:
                    fs.getxattr(e.path, name)
    except Exception:
        # Any parse error is an acceptable outcome; only crashes matter.
        pass


def main() -> None:
    atheris.Setup(sys.argv, test_one_input)
    atheris.Fuzz()


if __name__ == "__main__":
    main()
