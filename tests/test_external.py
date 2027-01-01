#!/usr/bin/env python3
"""Cross-checks qemu-fs write paths against independent external tools.

The unit/e2e suite already uses e2fsck, fsck.fat, ntfs-3g and pycdlib when
present.  This script covers a second set of tools that CI installs:

  * qemu-img check / qemu-img info on a fresh qcow2 after formatting and
    writing an ext4 filesystem through qemu-fs
  * fsck.erofs on an ERoFS image created and modified by qemu-fs
  * xorriso listing of an ISO 9660 image created and modified by qemu-fs

Run locally:
    python3 tests/test_external.py
In CI, pass --require-tools so a missing tool is a failure instead of a skip:
    python3 tests/test_external.py --require-tools
"""
import gc
import json
import os
import shutil
import subprocess
import sys
import tempfile

import qemu_fs as q

FAILED = []
PASSED = []


def check(name, cond, detail=""):
    if cond:
        PASSED.append(name)
        print(f"  PASS {name}")
    else:
        FAILED.append(name)
        print(f"  FAIL {name} {detail}")


def run(argv):
    p = subprocess.run(argv, capture_output=True, text=True)
    return p.returncode, (p.stdout or "") + (p.stderr or "")


def t_qemu_img(qemu_img):
    print("qemu-img: qcow2 + ext4 write path")
    td = tempfile.mkdtemp(prefix="qfs_ext_qcow2_")
    path = os.path.join(td, "disk.qcow2")
    try:
        rc, out = run([qemu_img, "create", "-f", "qcow2", path, "16M"])
        check("qemu-img create qcow2", rc == 0, out[-200:])
        if rc != 0:
            return
        img = q.open(path, writable=True)
        fs = img.format_fs("ext4", force=True, label="QFSIMG")
        fs.mkdir("/etc")
        fs.write_text("/etc/hostname", "ci-box\n")
        payload = bytes(range(256)) * 300
        fs.write_file("/big.bin", payload)
        del fs, img
        gc.collect()

        rc, out = run([qemu_img, "check", "-f", "qcow2", path])
        check("qemu-img check qcow2", rc == 0, out[-300:])

        rc, out = run([qemu_img, "info", "--output=json", path])
        try:
            info = json.loads(out) if rc == 0 else {}
        except ValueError:
            info = {}
        check("qemu-img info virtual size", info.get("virtual-size") == 16 << 20,
              str(info.get("virtual-size")))
        check("qemu-img info format", info.get("format") == "qcow2", str(info.get("format")))

        img = q.open(path)
        fs = img.filesystem()
        check("qcow2 reopen after qemu-img check",
              fs.kind_name == "ext4" and fs.read_text("/etc/hostname") == "ci-box\n" and
              fs.read_file("/big.bin") == payload)
        del fs, img
        gc.collect()
    finally:
        shutil.rmtree(td, ignore_errors=True)


def t_fsck_erofs(fsck_erofs):
    print("fsck.erofs: ERoFS write path")
    td = tempfile.mkdtemp(prefix="qfs_ext_erofs_")
    path = os.path.join(td, "rootfs.erofs")
    try:
        q.mkfs(path, "erofs", size=4 << 20, label="CIROFS")
        fs = q.open(path, writable=True).filesystem()
        fs.mkdir("/dir")
        fs.write_file("/hello.txt", b"hello erofs writer\n")
        fs.write_file("/dir/big.bin", (b"EROFSCONTENT-" * 16) * 80)
        fs.symlink("/link", "hello.txt")
        fs.set_meta("/hello.txt", 0o640, 1700000000)
        del fs
        gc.collect()

        rc, out = run([fsck_erofs, path])
        check("fsck.erofs clean", rc == 0, out[-300:])
    finally:
        shutil.rmtree(td, ignore_errors=True)


def t_xorriso(xorriso):
    print("xorriso: ISO 9660 write path")
    td = tempfile.mkdtemp(prefix="qfs_ext_iso_")
    path = os.path.join(td, "install.iso")
    try:
        q.mkfs(path, "iso", size=4 << 20, label="CIISO")
        fs = q.open(path, writable=True).filesystem()
        fs.mkdir("/dir")
        fs.write_file("/hello.txt", b"hello iso writer\n")
        fs.write_file("/dir/a_long_name.txt", b"rock ridge name\n")
        fs.write_file("/中文.txt", "你好 ISO9660\n".encode("utf-8"))
        del fs
        gc.collect()

        rc, out = run([xorriso, "-indev", path, "-find", "/"])
        check("xorriso reads image", rc == 0, out[-300:])
        check("xorriso sees files",
              "/hello.txt" in out and "/dir/a_long_name.txt" in out,
              out[-500:])
    finally:
        shutil.rmtree(td, ignore_errors=True)


def main():
    require = "--require-tools" in sys.argv[1:]
    tools = {
        "qemu-img": shutil.which("qemu-img"),
        "fsck.erofs": shutil.which("fsck.erofs"),
        "xorriso": shutil.which("xorriso"),
    }
    missing = [name for name, path in tools.items() if not path]
    if missing:
        msg = "missing external tools: " + ", ".join(missing)
        if require:
            print("FAIL " + msg)
            return 1
        print("SKIP " + msg)

    if tools["qemu-img"]:
        t_qemu_img(tools["qemu-img"])
    if tools["fsck.erofs"]:
        t_fsck_erofs(tools["fsck.erofs"])
    if tools["xorriso"]:
        t_xorriso(tools["xorriso"])

    print(f"\n{len(PASSED)} passed, {len(FAILED)} failed")
    if FAILED:
        print("FAILED:")
        for name in FAILED:
            print("  -", name)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
