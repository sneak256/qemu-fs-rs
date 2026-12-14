#!/usr/bin/env python3
"""qemu-fs 演示：打开各种镜像，浏览分区与文件系统。

用法:
    python3 examples/demo.py [镜像文件 ...]
默认使用 tests/images 下的样例镜像。
"""
import glob
import os
import sys

import qemu_fs


def fmt_size(n):
    for unit in ("B", "KiB", "MiB", "GiB", "TiB"):
        if n < 1024 or unit == "TiB":
            return f"{n:.1f} {unit}" if unit != "B" else f"{n} B"
        n /= 1024


def show(path):
    print(f"\n=== {os.path.basename(path)} ===")
    img = qemu_fs.open(path)
    info = img.info()
    print(f"格式: {img.format}   虚拟大小: {fmt_size(img.size)}")
    for k, v in info["details"].items():
        print(f"  {k}: {v}")

    parts = img.partitions()
    if parts:
        print(f"分区表: {parts[0].scheme}，{len(parts)} 个分区")
        for p in parts:
            print(f"  #{p.index} {p.kind:<22} {fmt_size(p.start):>10} +{fmt_size(p.length)} {p.label}")

    fs = None
    label = None
    try:
        fs = img.filesystem()
        label = fs.kind_name
    except RuntimeError as e:
        if parts:
            for p in parts:
                try:
                    fs = p.filesystem()
                    label = f"{fs.kind_name} (partition {p.index})"
                    break
                except RuntimeError:
                    fs = None
        if fs is None:
            print(f"文件系统: 无法打开 ({e})")
            return
    print(f"文件系统: {label}")
    for e in fs.ls("/"):
        kind = "dir " if e.is_dir else ("link" if e.is_symlink else "file")
        print(f"  {kind} {fmt_size(e.size):>10}  {e.path}")
    for name in ("/hello.txt", "/etc/hostname"):
        if fs.exists(name):
            print(f"  -> {name}: {fs.read_text(name).strip()[:60]}")


def main():
    paths = sys.argv[1:]
    if not paths:
        here = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
        paths = sorted(glob.glob(os.path.join(here, "tests", "images", "*.img")))
        paths += sorted(glob.glob(os.path.join(here, "tests", "images", "*.qcow2")))
    for p in paths:
        try:
            show(p)
        except Exception as e:  # noqa: BLE001
            print(f"\n=== {os.path.basename(p)} ===\n  跳过: {e}")


if __name__ == "__main__":
    main()
