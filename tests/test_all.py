import shutil
import tempfile
import struct
import subprocess
#!/usr/bin/env python3
"""End-to-end tests for the qemu_fs Python module."""
import gc
import glob
import hashlib
import os
import sys

import qemu_fs as q

HERE = os.path.dirname(os.path.abspath(__file__))
IMG = os.path.join(HERE, "images")
FAILED = []
PASSED = []


def pattern(n, tag=b"QEMUFS"):
    block = (tag + b"-" + bytes(range(32))) * (n // 38 + 1)
    return block[:n]


def _which(name):
    return shutil.which(name)


def _run(argv, rc=False):
    p = subprocess.run(argv, capture_output=True, text=True)
    text = (p.stdout or "") + (p.stderr or "")
    return p.returncode, text


def check(name, cond, detail=""):
    if cond:
        PASSED.append(name)
        print(f"  PASS {name}")
    else:
        FAILED.append(name)
        print(f"  FAIL {name} {detail}")


def expect_bytes(name, got, want, n=16):
    m = min(len(want), n)
    if got[:m] != want[:m]:
        check(name, False, f"\n    got  {got[:m]!r}\n    want {want[:m]!r}")
    else:
        check(name, True)


def t_qcow2(path, version):
    img = q.open(path)
    tag = f"qcow2 v{version}"
    check(f"{tag} format", img.format == "qcow2", img.format)
    check(f"{tag} size", img.size == 3 * 65536, img.size)
    expect_bytes(f"{tag} data cluster", img.read(0, 16), b"QCOW2DATA-")
    expect_bytes(f"{tag} compressed cluster", img.read(65536, 16), b"COMPRESSED-")
    check(f"{tag} unallocated zero", img.read(2 * 65536, 16) == b"\0" * 16)
    info = img.info()
    check(f"{tag} info version", info["details"].get("version") == str(version))
    check(f"{tag} cluster_size", info["details"]["cluster_size"] == "65536")


def t_qcow():
    img = q.open(os.path.join(IMG, "disk.qcow"))
    check("qcow format", img.format == "qcow", img.format)
    check("qcow size", img.size == 3 * 4096, img.size)
    expect_bytes("qcow data", img.read(0, 16), b"QCOW1DAT-")
    expect_bytes("qcow compressed", img.read(4096, 16), b"QCOW1CMP-")
    check("qcow unallocated", img.read(8192, 16) == b"\0" * 16)


def t_vdi():
    img = q.open(os.path.join(IMG, "disk.vdi"))
    check("vdi format", img.format == "vdi", img.format)
    check("vdi size", img.size == 2 * 1024 * 1024, img.size)
    expect_bytes("vdi data", img.read(0, 16), b"VDIDATA-")
    check("vdi second block zero", img.read(1024 * 1024, 16) == b"\0" * 16)
    check("vdi block_size", img.info()["details"]["block_size"] == "1048576")


def t_vpc(path, name, fixed):
    img = q.open(path)
    check(f"{name} format", img.format == "vpc", img.format)
    expect_bytes(f"{name} data", img.read(0, 16), b"VPCFIX-" if fixed else b"VPCBLK-")
    check(f"{name} size", img.size == (512 * 1024 if fixed else 2 * 1024 * 1024), img.size)
    det = img.info()["details"]
    check(f"{name} type", det["disk_type"] == ("fixed" if fixed else "dynamic"), det)
    if not fixed:
        check(f"{name} trailing zero", img.read(2 * 1024 * 1024 - 16, 16) == b"\0" * 16)


def t_qed():
    img = q.open(os.path.join(IMG, "disk.qed"))
    check("qed format", img.format == "qed", img.format)
    check("qed size", img.size == 4096, img.size)
    expect_bytes("qed data", img.read(0, 16), b"QEDDATA-")


def t_bochs():
    img = q.open(os.path.join(IMG, "disk.bochs"))
    check("bochs format", img.format == "bochs", img.format)
    check("bochs size", img.size == 65536, img.size)
    expect_bytes("bochs data", img.read(0, 16), b"BOCHSDT-")


def t_cloop():
    img = q.open(os.path.join(IMG, "disk.cloop"))
    check("cloop format", img.format == "cloop", img.format)
    check("cloop size", img.size == 3 * 65536, img.size)
    expect_bytes("cloop block0", img.read(0, 16), b"CLOOP00-")
    expect_bytes("cloop block1", img.read(65536, 16), b"CLOOP01-")
    check("cloop block2 zero", img.read(2 * 65536, 16) == b"\0" * 16)


def t_vmdk():
    img = q.open(os.path.join(IMG, "disk.vmdk"))
    check("vmdk format", img.format == "vmdk", img.format)
    check("vmdk size", img.size == 65536, img.size)
    expect_bytes("vmdk grain0", img.read(0, 16), b"VMDK00-")
    expect_bytes("vmdk grain1", img.read(2048, 16), b"VMDK01-")
    expect_bytes("vmdk grain3", img.read(6144, 16), b"VMDK03-")


def t_parallels():
    img = q.open(os.path.join(IMG, "disk.parallels"))
    check("parallels format", img.format == "parallels", img.format)
    check("parallels size", img.size == 1024 * 1024, img.size)
    expect_bytes("parallels data", img.read(0, 16), b"PRLDATA-")


def t_dmg():
    img = q.open(os.path.join(IMG, "disk.dmg"))
    check("dmg format", img.format == "dmg", img.format)
    check("dmg size", img.size == 4096, img.size)
    expect_bytes("dmg data", img.read(0, 16), b"DMGDATA-")


def t_vhdx():
    img = q.open(os.path.join(IMG, "disk.vhdx"))
    check("vhdx format", img.format == "vhdx", img.format)
    check("vhdx size", img.size == 2 * 1024 * 1024, img.size)
    expect_bytes("vhdx data", img.read(0, 16), b"VHDXDAT-")
    check("vhdx unallocated", img.read(1024 * 1024, 16) == b"\0" * 16)


def t_fat32():
    img = q.open(os.path.join(IMG, "fat32.img"))
    fs = img.filesystem()
    check("fat32 detect", fs.kind_name == "fat32", fs.kind_name)
    names = [e.name for e in fs.ls("/")]
    check("fat32 ls", any(n.lower() == "hello.txt" for n in names), names)
    content = fs.read_file("/hello.txt")
    check("fat32 read", content == b"Hello from FAT32 inside qemu-fs\n", content)
    st = fs.stat("/hello.txt")
    check("fat32 stat size", st.size == len(content), st.size)


def t_ext4():
    img = q.open(os.path.join(IMG, "ext4.img"))
    fs = img.filesystem()
    check("ext4 detect", fs.kind_name == "ext4", fs.kind_name)
    names = sorted(e.name for e in fs.ls("/"))
    check("ext4 ls", {"hello.txt", "etc", "big.bin"} <= set(names), names)
    content = fs.read_file("/hello.txt")
    check("ext4 read small", content.startswith(b"Hello from ext4 inside qemu-fs\n") and len(content) == 620, len(content))
    big = fs.read_file("/big.bin")
    check("ext4 read big size", len(big) == 70000, len(big))
    check("ext4 read big content", big == pattern(70000, b"EXT4BIG"))
    host = fs.read_text("/etc/hostname").strip()
    check("ext4 nested", host == "qemu-fs-test", host)
    e = fs.stat("/big.bin")
    check("ext4 inode", e.inode > 0, e.inode)


def t_partitions(path, name, scheme):
    img = q.open(path)
    parts = img.partitions()
    check(f"{name} count", len(parts) == 1, len(parts))
    if not parts:
        return
    p = parts[0]
    check(f"{name} scheme", p.scheme == scheme, p.scheme)
    fs = p.filesystem()
    check(f"{name} fs", fs.kind_name == "ext4", fs.kind_name)
    check(f"{name} read", fs.read_text("/hello.txt").startswith("Hello from ext4"))
    if scheme == "gpt":
        check(f"{name} label", p.label == "rootfs", p.label)
    # auto-pick
    fs2 = img.filesystem()
    check(f"{name} auto fs", fs2.kind_name == "ext4", fs2.kind_name)


def t_extl2():
    img = q.open(os.path.join(IMG, "disk_extl2.qcow2"))
    check("extl2 format", img.format == "qcow2", img.format)
    check("extl2 flag", img.info()["details"]["extended_l2"] == "true")
    expect_bytes("extl2 allocated half", img.read(0, 16), b"EXT_L2DA-")
    # subclusters 0-15 of 32 allocated -> first half of cluster has data, rest zero
    want15 = pattern(65536, b"EXT_L2DA")[15 * 2048:15 * 2048 + 16]
    check("extl2 subcluster 15", img.read(15 * 2048, 16) == want15)
    check("extl2 subcluster 16 zero", img.read(16 * 2048, 16) == b"\0" * 16, img.read(16 * 2048, 16))


def t_vmdk_stream():
    img = q.open(os.path.join(IMG, "disk_stream.vmdk"))
    check("vmdk stream format", img.format == "vmdk", img.format)
    check("vmdk stream compressed", img.info()["details"]["compressed"] == "true")
    expect_bytes("vmdk stream grain0", img.read(0, 16), b"VMDKS00-")
    expect_bytes("vmdk stream grain2", img.read(4096, 16), b"VMDKS02-")


def t_dmg_zlib():
    img = q.open(os.path.join(IMG, "disk_zlib.dmg"))
    check("dmg zlib format", img.format == "dmg", img.format)
    check("dmg zlib size from koly", img.size == 8192, img.size)
    expect_bytes("dmg zlib data", img.read(0, 16), b"DMGZLIB-")
    # second descriptor is an ignored (zero) chunk
    expect_bytes("dmg ignored chunk zeros", img.read(4096, 16), b"\0" * 16)
    expect_bytes("dmg zlib last sector", img.read(8192 - 16, 16), b"\0" * 16)


def t_gpt_no_mbr():
    """UDIF DMGs made by hdiutil leave sector 0 zeroed (no 0x55AA) and put
    the GPT header at LBA 1; partition parsing must still find it."""
    blob = bytearray(3 * 512)
    hdr = blob[512:1024]
    hdr[0:8] = b"EFI PART"
    struct.pack_into("<Q", hdr, 72, 2)      # partition entry LBA
    struct.pack_into("<I", hdr, 80, 1)     # number of entries
    struct.pack_into("<I", hdr, 84, 128)   # entry size
    ent = blob[1024:1152]
    ent[0:16] = bytes.fromhex("ef57347c0000aa11aa1100306543ecac")  # Apple APFS
    struct.pack_into("<Q", ent, 32, 40)    # first LBA
    struct.pack_into("<Q", ent, 40, 41)    # last LBA
    name = "Apple APFS".encode("utf-16-le")
    ent[56:56 + len(name)] = name
    blob[512:1024] = hdr
    blob[1024:1152] = ent
    img = q.open_memory(bytes(blob))
    parts = img.partitions()
    check("gpt without mbr signature detected", len(parts) == 1, str(parts))
    if parts:
        p = parts[0]
        check("gpt no mbr partition geometry",
              p.scheme == "gpt" and p.kind == "Apple APFS" and
              p.start == 40 * 512 and p.length == 2 * 512,
              f"{p.scheme} {p.kind} {p.start} {p.length}")


def t_backing():
    img = q.open(os.path.join(IMG, "overlay.qcow2"), allow_backing=True)
    check("backing name", img.info()["details"]["backing_file"] == "base.qcow2")
    expect_bytes("backing read through", img.read(0, 16), b"BASEDATA-")
    expect_bytes("backing own cluster", img.read(65536, 16), b"OVERLAYD-")


def _patch_qcow2_backing(src, dst, name):
    blob = bytearray(open(src, "rb").read())
    off = struct.unpack_from(">Q", blob, 8)[0]
    cap = struct.unpack_from(">I", blob, 16)[0]
    raw = name.encode()
    if off + len(raw) > len(blob):
        raise RuntimeError("qcow2 header has no room for backing name")
    blob[off:off + cap] = b"\0" * cap
    blob[off:off + len(raw)] = raw
    struct.pack_into(">I", blob, 16, len(raw))
    with open(dst, "wb") as f:
        f.write(blob)


def t_qcow2_backing_escape():
    """A backing name from the image must not reach outside its directory."""
    print("qcow2 backing escape")
    src = os.path.join(IMG, "overlay.qcow2")
    if not os.path.exists(src):
        print("  SKIP qcow2 backing escape (no overlay.qcow2)")
        return
    td = tempfile.mkdtemp(prefix="qfs_backing_", dir=tempfile.gettempdir())
    outer = os.path.dirname(td)
    secret = os.path.join(outer, "_qfs_backing_secret.qcow2")
    outside = os.path.join(outer, "_qfs_backing_outside.qcow2")
    try:
        with open(secret, "wb") as f:
            f.write(b"SECRET-BACKING" * 100)
        # Default: the backing name is parsed for info but never opened.
        default = os.path.join(td, "default.qcow2")
        _patch_qcow2_backing(src, default, "/etc/passwd")
        img = q.open(default)
        check("qcow2 backing disabled by default",
              img.info()["details"].get("backing_file") == "/etc/passwd")
        try:
            img.read(0, 16)
            check("qcow2 disabled backing does not read", False, "read succeeded")
        except Exception as exc:
            check("qcow2 disabled backing does not read",
                  "backing" in str(exc) and "disabled" in str(exc), str(exc)[:120])
        cases = [
            ("absolute", "/etc/passwd"),
            ("relative escape", "../" + os.path.basename(secret)),
        ]
        for label, name in cases:
            dst = os.path.join(td, label.replace(" ", "_") + ".qcow2")
            _patch_qcow2_backing(src, dst, name)
            try:
                q.open(dst, allow_backing=True)
                check(f"qcow2 rejects {label} backing", False, "image opened")
            except Exception as exc:
                check(f"qcow2 rejects {label} backing",
                      "absolute" in str(exc) or "outside" in str(exc), str(exc)[:120])
        # A symlink inside the image directory that points outside it.
        with open(outside, "wb") as f:
            f.write(b"OUTSIDE-BACKING" * 100)
        dst = os.path.join(td, "symlink.qcow2")
        _patch_qcow2_backing(src, dst, "base.qcow2")
        os.symlink(outside, os.path.join(td, "base.qcow2"))
        try:
            q.open(dst, allow_backing=True)
            check("qcow2 rejects symlink backing escape", False, "image opened")
        except Exception as exc:
            check("qcow2 rejects symlink backing escape",
                  "outside" in str(exc), str(exc)[:120])
        os.remove(os.path.join(td, "base.qcow2"))
        # The normal same-directory backing must still work (t_backing also covers it).
        shutil.copyfile(os.path.join(IMG, "base.qcow2"), os.path.join(td, "base.qcow2"))
        ok = os.path.join(td, "ok.qcow2")
        _patch_qcow2_backing(src, ok, "base.qcow2")
        try:
            q.open(ok, allow_backing=True)
            check("qcow2 accepts in-directory backing", True)
        except Exception as exc:
            check("qcow2 accepts in-directory backing", False, str(exc)[:120])
    finally:
        for f in (secret, outside):
            if os.path.exists(f):
                os.remove(f)
        shutil.rmtree(td, ignore_errors=True)


def t_probe():
    res = q.probe(os.path.join(IMG, "disk.qcow2"))
    check("probe qcow2", res and res[0]["format"] == "qcow2", res)
    res = q.probe(os.path.join(IMG, "disk.vhdx"))
    check("probe vhdx", res and res[0]["format"] == "vhdx", res)
    res = q.probe(os.path.join(IMG, "disk.dmg"))
    check("probe dmg", res and res[0]["format"] == "dmg", res)


def t_errors():
    try:
        q.open(os.path.join(IMG, "disk.qcow2"), "vdi")
        check("wrong format raises", False)
    except (RuntimeError, OSError):
        check("wrong format raises", True)
    try:
        q.open("/nonexistent/file.img")
        check("missing file raises", False)
    except (RuntimeError, OSError):
        check("missing file raises", True)



def t_write_fat():
    """FAT32: create files, long names, directories, delete, then read back."""
    src = os.path.join(IMG, "fat32.img")
    if not os.path.exists(src):
        print("  SKIP fat write (no image)")
        return
    work = os.path.join(IMG, "_fat_write.img")
    with open(src, "rb") as f:
        blob = f.read()
    with open(work, "wb") as f:
        f.write(blob)
    try:
        fs = q.open(work, writable=True).filesystem()
        check("fat writable", fs.writable())
        fs.mkdir("/wdir")
        fs.create("/wdir/a-rather-long-file-name.txt", b"fat write payload\n")
        fs.create("/WROOT.TXT", b"root payload\n")
        check("fat write readback", fs.read_text("/wdir/a-rather-long-file-name.txt").strip() == "fat write payload")
        names = [e.name for e in fs.ls("/wdir")]
        check("fat write long name listed", "a-rather-long-file-name.txt" in names, str(names))
        fs.remove("/WROOT.TXT")
        check("fat write delete", not fs.exists("/WROOT.TXT"))
        fs.remove("/wdir/a-rather-long-file-name.txt")
        fs.remove("/wdir")
    finally:
        os.remove(work)


def t_write_ext4():
    src = os.path.join(IMG, "ext4.img")
    if not os.path.exists(src):
        print("  SKIP ext4 write (no image)")
        return
    work = os.path.join(IMG, "_ext4_write.img")
    with open(src, "rb") as f:
        blob = f.read()
    with open(work, "wb") as f:
        f.write(blob)
    try:
        fs = q.open(work, writable=True).filesystem()
        check("ext4 writable", fs.writable())
        fs.mkdir("/wd")
        fs.create("/wd/nested.txt", b"ext4 nested\n")
        payload = bytes(range(256)) * 3000
        fs.create("/wd/blob.bin", payload)
        check("ext4 write small", fs.read_text("/wd/nested.txt").strip() == "ext4 nested")
        got = fs.read_file("/wd/blob.bin")
        check("ext4 write big size", len(got) == len(payload), str(len(got)))
        check("ext4 write big bytes", got == payload)
        fs.remove("/wd/blob.bin")
        fs.remove("/wd/nested.txt")
        fs.remove("/wd")
        check("ext4 delete dir", not fs.exists("/wd"))
    finally:
        os.remove(work)


def t_write_ntfs():
    src = os.path.join(IMG, "ntfs.img")
    if not os.path.exists(src):
        print("  SKIP ntfs write (no image)")
        return
    work = os.path.join(IMG, "_ntfs_write.img")
    with open(src, "rb") as f:
        blob = f.read()
    with open(work, "wb") as f:
        f.write(blob)
    try:
        fs = q.open(work, writable=True).filesystem()
        check("ntfs writable", fs.writable())
        caps = fs.capabilities()
        check("ntfs capability create", caps.get("create") is True, str(caps))
        check("ntfs capability remove", caps.get("remove") is True, str(caps))
        check("ntfs capability rename", caps.get("rename") is True, str(caps))
        check("ntfs capability truncate on", caps.get("truncate") is True, str(caps))
        check("ntfs capability complete write set",
              all(caps.get(k) is True for k in ("symlink", "mtime", "xattr", "link"))
              and caps.get("chmod") is False, str(caps))
        check("ntfs supports remove", fs.supports("remove") is True)
        fs.mkdir("/wdir")
        for i in range(10):
            fs.create(f"/wdir/f{i}.txt", f"ntfs file {i}\n".encode())
        fs.mkdir("/wdir/sub")
        fs.create("/wdir/sub/deep.txt", b"ntfs deep\n")
        payload = bytes(range(256)) * 1500
        fs.create("/wdir/big.bin", payload)
        check("ntfs write many entries", len(fs.ls("/wdir")) == 12, str(len(fs.ls("/wdir"))))
        check("ntfs write nested", fs.read_text("/wdir/sub/deep.txt").strip() == "ntfs deep")
        check("ntfs write big", fs.read_file("/wdir/big.bin") == payload)
        streams = fs.streams("/wdir/big.bin")
        check("ntfs streams default", len(streams) == 1 and streams[0][0] == "", str(streams))
        fs.create("/hello.txt", b"overwritten via rust\n")
        check("ntfs overwrite", fs.read_text("/hello.txt").strip() == "overwritten via rust")

        # remove file and nested entries
        fs.remove("/wdir/f9.txt")
        check("ntfs remove file", not fs.exists("/wdir/f9.txt") and len(fs.ls("/wdir")) == 11)
        fs.remove("/wdir/sub/deep.txt")
        fs.remove("/wdir/sub")
        check("ntfs remove dir", not fs.exists("/wdir/sub"))
        try:
            fs.remove("/")
        except Exception as e:
            check("ntfs remove root rejected", "root" in str(e).lower(), str(e)[:80])
        else:
            check("ntfs remove root rejected", False, "removed /")

        # same-directory and cross-directory rename, overwrite semantics
        fs.rename("/wdir/f0.txt", "/wdir/renamed0.txt")
        check("ntfs rename same dir",
              not fs.exists("/wdir/f0.txt") and
              fs.read_text("/wdir/renamed0.txt").strip() == "ntfs file 0")
        fs.mkdir("/wdest")
        fs.create("/wdest/old.txt", b"old\n")
        fs.rename("/wdir/f1.txt", "/wdest/old.txt")
        check("ntfs rename overwrite file",
              not fs.exists("/wdir/f1.txt") and
              fs.read_text("/wdest/old.txt").strip() == "ntfs file 1")
        fs.rename("/wdir/f2.txt", "/wdest/moved2.txt")
        check("ntfs rename cross dir",
              not fs.exists("/wdir/f2.txt") and
              fs.read_text("/wdest/moved2.txt").strip() == "ntfs file 2")
        fs.mkdir("/tree")
        fs.mkdir("/tree/inner")
        fs.create("/tree/inner/x.txt", b"x")
        fs.rename("/tree", "/wdest/tree2")
        check("ntfs rename directory",
              not fs.exists("/tree") and
              fs.read_text("/wdest/tree2/inner/x.txt").strip() == "x")
        try:
            fs.rename("/wdest/tree2", "/wdest/tree2/inner/x")
        except Exception as e:
            check("ntfs rename into itself rejected", "itself" in str(e), str(e)[:80])
        else:
            check("ntfs rename into itself rejected", False, "succeeded")
        fs.mkdir("/empty")
        fs.mkdir("/empty2")
        fs.rename("/empty", "/empty2")
        check("ntfs rename overwrite empty dir",
              not fs.exists("/empty") and fs.exists("/empty2"))
        fs.mkdir("/nonempty")
        fs.create("/nonempty/y", b"y")
        try:
            fs.rename("/empty2", "/nonempty")
        except Exception as e:
            check("ntfs rename nonempty dir rejected", "not empty" in str(e), str(e)[:80])
        else:
            check("ntfs rename nonempty dir rejected", False, "succeeded")
        try:
            fs.rename("/empty2", "/wdest/moved2.txt")
        except Exception as e:
            check("ntfs rename type mismatch rejected",
                  "directory with a file" in str(e), str(e)[:90])
        else:
            check("ntfs rename type mismatch rejected", False, "succeeded")

        # Root directory uses $INDEX_ALLOCATION; its index is rebuilt on
        # remove/rename and must stay usable for lookups and ntfs tools.
        fs.rename("/hello.txt", "/hello2.txt")
        check("ntfs root rename", not fs.exists("/hello.txt") and
              fs.read_text("/hello2.txt").strip() == "overwritten via rust")
        fs.remove("/hello2.txt")
        check("ntfs root remove", not fs.exists("/hello2.txt") and fs.exists("/wdest"))
        # Creating into an already indexed directory must keep separators sorted.
        fs.create("/zzz-after.txt", b"zzz")
        fs.create("/aaa-after.txt", b"aaa")
        check("ntfs indexed dir create",
              fs.read_text("/zzz-after.txt").strip() == "zzz" and
              fs.read_text("/aaa-after.txt").strip() == "aaa")

        # Optional independent check with ntfs-3g's ntfsfix if available.
        env = os.environ.copy()
        nft = _which("ntfsfix")
        if not nft and os.environ.get("NTFS_TOOLS"):
            cand = os.path.join(os.environ["NTFS_TOOLS"], "ntfsfix")
            if os.path.exists(cand):
                nft = cand
        if nft:
            # Release the writable handle so ntfsfix can take its own lock.
            del fs
            gc.collect()
            tools_dir = os.path.dirname(os.path.dirname(nft))
            libd = os.path.join(tools_dir, "libntfs-3g", ".libs")
            if os.path.isdir(libd):
                env["LD_LIBRARY_PATH"] = libd + (":" + env["LD_LIBRARY_PATH"] if env.get("LD_LIBRARY_PATH") else "")
            pp = subprocess.run([nft, "-n", work], capture_output=True, text=True, env=env)
            check("ntfs ntfsfix clean", pp.returncode == 0 and "successfully" in (pp.stdout + pp.stderr).lower(),
                  (pp.stdout + pp.stderr)[-160:])
    finally:
        os.remove(work)


def t_ext4_inline():
    src = os.path.join(IMG, "ext4_inline.img")
    if not os.path.exists(src):
        print("  SKIP ext4 inline_data (no image)")
        return
    fs = q.open(src).filesystem()
    check("ext4 inline read", fs.read_text("/small.txt").strip() == "inline test content")
    work = os.path.join(IMG, "_ext4_inline_write.img")
    with open(src, "rb") as f:
        blob = bytearray(f.read())
    state = int.from_bytes(blob[1024 + 0x3a:1026 + 0x3a], "little")
    # pretend the volume was unmounted cleanly: bit 0 set, error bit clear
    blob[1024 + 0x3a:1026 + 0x3a] = ((state | 1) & ~2).to_bytes(2, "little")
    with open(work, "wb") as f:
        f.write(blob)
    try:
        wfs = q.open(work, writable=True).filesystem()
        if wfs.writable():
            long_text = b"x" * 2000
            wfs.write_file("/small.txt", long_text)
            check("ext4 inline to extents", wfs.read_file("/small.txt") == long_text)
            check("ext4 inline keeps size", wfs.stat("/small.txt").size == len(long_text))
            rc, out = _run(["e2fsck", "-fn", work]) if _which("e2fsck") else (0, "")
            check("ext4 inline conversion fsck clean", rc == 0, out[-200:])
        else:
            print("  SKIP ext4 inline write (volume dirty)")
    finally:
        os.remove(work)


def t_ntfs_compressed_read():
    src = os.path.join(IMG, "ntfs_compressed.img")
    if not os.path.exists(src):
        print("  SKIP ntfs compressed (no image)")
        return
    fs = q.open(src).filesystem()
    got = fs.read_file("/comp.bin")
    check("ntfs compressed read", got.startswith(b"hello compressed world.") and len(got) == 3000, str(len(got)))



def t_ntfs_lznt1():
    src = os.path.join(IMG, "ntfs_lznt1.img")
    if not os.path.exists(src):
        print("  SKIP ntfs lznt1 (no image)")
        return
    fs = q.open(src).filesystem()
    got = fs.read_file("/comp.bin")
    want = (b"hello compressed world. " * 150)[:3000]
    check("ntfs lznt1 real chunk", got == want, f"{len(got)} vs {len(want)}")


def t_ntfs_ads():
    path = os.path.join(IMG, "ntfs_ads.img")
    if not os.path.exists(path):
        print("  SKIP ntfs ads (no image)")
        return
    fs = q.open(path).filesystem()
    streams = dict(fs.streams("/hello.txt"))
    check("ntfs ads listed", "myStream" in streams, str(streams))
    check("ntfs ads content", fs.read_stream("/hello.txt", "myStream").strip() == b"stream payload here")
    check("ntfs ads default intact", fs.read_text("/hello.txt").startswith("Hello from NTFS"))



def t_write_ext4_dirs():
    src = os.path.join(IMG, "ext4.img")
    if not os.path.exists(src):
        print("  SKIP ext4 big dir (no image)")
        return
    work = os.path.join(IMG, "_ext4_bigdir.img")
    shutil.copyfile(src, work)
    try:
        fs = q.open(work, writable=True).filesystem()
        fs.mkdir("/big")
        for i in range(400):
            fs.create(f"/big/file{i:04d}_longname.txt", b"x" * 10)
        names = fs.list("/big")
        check("ext4 400-entry dir", len(names) == 400, str(len(names)))
        check("ext4 big dir read", fs.read_text("/big/file0399_longname.txt") == "xxxxxxxxxx")
        rc, out = _run(["e2fsck", "-fn", work]) if _which("e2fsck") else (0, "")
        check("ext4 big dir fsck clean", rc == 0, out[-200:])
        # shrink again: removal must release the extent tree blocks
        for i in range(0, 400, 2):
            fs.remove(f"/big/file{i:04d}_longname.txt")
        check("ext4 big dir delete", len(fs.list("/big")) == 200)
        rc, out = _run(["e2fsck", "-fn", work]) if _which("e2fsck") else (0, "")
        check("ext4 big dir delete fsck clean", rc == 0, out[-200:])
    finally:
        os.remove(work)


def t_write_ext4_htree():
    src = os.path.join(IMG, "ext4.img")
    if not os.path.exists(src) or not _which("e2fsck"):
        print("  SKIP ext4 htree write (missing image or e2fsck)")
        return
    work = os.path.join(IMG, "_ext4_htree.img")
    shutil.copyfile(src, work)
    try:
        fs = q.open(work, writable=True).filesystem()
        fs.mkdir("/idx")
        for i in range(150):
            fs.create(f"/idx/e{i:04d}_name.txt", b"z")
        rc, _ = _run(["e2fsck", "-fyD", work])
        fs = q.open(work, writable=True).filesystem()
        before = len(fs.list("/idx"))
        fs.create("/idx/added.txt", b"hello htree")
        fs.remove("/idx/e0000_name.txt")
        check("ext4 htree rewrite list", len(fs.list("/idx")) == before, f"{before} -> {len(fs.list('/idx'))}")
        check("ext4 htree rewrite read", fs.read_text("/idx/added.txt") == "hello htree")
        rc, out = _run(["e2fsck", "-fn", work])
        check("ext4 htree write fsck clean", rc == 0, out[-200:])
    finally:
        os.remove(work)



def _ext4_block_numbers(path, target):
    p = subprocess.run(["debugfs", "-R", f"blocks {target}", path],
                       capture_output=True, text=True)
    return [int(x) for x in p.stdout.split() if x.isdigit()]


def t_ext4_journal_replay():
    if not (_which("mkfs.ext4") and _which("debugfs") and _which("e2fsck")):
        print("  SKIP ext4 journal replay (missing e2fsprogs)")
        return
    work = os.path.join(IMG, "_ext4_journal.img")
    try:
        if os.path.exists(work):
            os.remove(work)
        with open(work, "wb") as f:
            f.truncate(16 << 20)
        rc, out = _run(["mkfs.ext4", "-q", "-F", "-b", "1024",
                        "-O", "^metadata_csum,^uninit_bg,^64bit", work])
        if rc != 0:
            print("  SKIP ext4 journal replay (mkfs failed)")
            return
        payload = os.path.join(IMG, "_jpayload.txt")
        with open(payload, "w") as f:
            f.write("hello original\n")
        _run(["debugfs", "-w", "-R", f"write {payload} /hello.txt", work])
        world = os.path.join(IMG, "_jworld.txt")
        with open(world, "w") as f:
            f.write("world original\n")
        _run(["debugfs", "-w", "-R", f"write {world} /world.txt", work])
        hello_blk = _ext4_block_numbers(work, "/hello.txt")[0]
        world_blk = _ext4_block_numbers(work, "/world.txt")[0]
        jblocks = _ext4_block_numbers(work, "<8>")
        jstart = jblocks[0]
        bs = 1024
        maxlen = len(jblocks)
        img = bytearray(open(work, "rb").read())
        BIG = 0xC03B3998

        def put(i, data):
            off = (jstart + i) * bs
            img[off:off + bs] = data

        jsb = bytearray(bs)
        struct.pack_into(">III", jsb, 0, BIG, 4, 0)
        struct.pack_into(">IIIII", jsb, 0x0C, bs, maxlen, 1, 7, 1)
        jsb[0x30:0x40] = bytes(img[1024 + 0x68:1024 + 0x78])
        struct.pack_into(">I", jsb, 0x40, 1)
        put(0, jsb)
        rev = bytearray(bs)
        struct.pack_into(">III", rev, 0, BIG, 5, 7)
        struct.pack_into(">II", rev, 12, 20, hello_blk)
        put(1, rev)
        desc = bytearray(bs)
        struct.pack_into(">III", desc, 0, BIG, 1, 7)
        struct.pack_into(">IHH", desc, 12, hello_blk, 0, 0x02)
        struct.pack_into(">IHH", desc, 20, world_blk, 0, 0x0A)
        put(2, desc)
        d1 = bytearray(bs)
        d1[:10] = b"REVOKED!!!"
        put(3, d1)
        d2 = bytearray(bs)
        d2[:15] = b"WORLD-REPLAYED\n"
        put(4, d2)
        commit = bytearray(bs)
        struct.pack_into(">III", commit, 0, BIG, 2, 7)
        put(5, commit)
        struct.pack_into("<H", img, 1024 + 0x3A, 0)
        incompat = struct.unpack_from("<I", img, 1024 + 0x60)[0] | 4
        struct.pack_into("<I", img, 1024 + 0x60, incompat)
        open(work, "wb").write(img)

        before = hashlib.sha256(open(work, "rb").read()).hexdigest()
        ro = q.open(work).filesystem()
        check("ext4 default open is read-only", not ro.writable())
        try:
            ro.create("/nope.txt", b"x")
            check("ext4 default open refuses write", False, "write went through")
        except Exception as exc:
            check("ext4 default open refuses write", ("read-only" in str(exc) or "recovery" in str(exc)), str(exc)[:60])
        after = hashlib.sha256(open(work, "rb").read()).hexdigest()
        check("ext4 default open leaves image untouched", before == after)
        fs = q.open(work, writable=True).filesystem(replay=True)
        check("ext4 journal makes volume writable", fs.writable())
        check("ext4 journal revoke honoured",
              fs.read_text("/hello.txt").strip() == "hello original")
        check("ext4 journal replay applied",
              fs.read_text("/world.txt").strip() == "WORLD-REPLAYED")
        fs.create("/post.txt", b"written after replay")
        check("ext4 post-replay write", fs.read_text("/post.txt") == "written after replay")
        rc, out = _run(["e2fsck", "-fn", work])
        check("ext4 journal replay fsck clean", rc == 0, out[-200:])
    finally:
        for f in (work, os.path.join(IMG, "_jpayload.txt"), os.path.join(IMG, "_jworld.txt")):
            if os.path.exists(f):
                os.remove(f)



def t_write_ext4_fragmented():
    src = os.path.join(IMG, "ext4.img")
    if not os.path.exists(src):
        print("  SKIP ext4 fragmented write (no image)")
        return
    work = os.path.join(IMG, "_ext4_frag.img")
    shutil.copyfile(src, work)
    try:
        fs = q.open(work, writable=True).filesystem()
        fs.mkdir("/f")
        for i in range(300):
            fs.create(f"/f/x{i:03d}.bin", b"A" * 700)
        for i in range(0, 300, 2):
            fs.remove(f"/f/x{i:03d}.bin")
        blob = bytes(700 * 200)
        fs.create("/frag.bin", blob)
        check("ext4 fragmented file", fs.read_file("/frag.bin") == blob)
        rc, out = _run(["e2fsck", "-fn", work]) if _which("e2fsck") else (0, "")
        check("ext4 fragmented fsck clean", rc == 0, out[-200:])
    finally:
        os.remove(work)



def t_extract_host_symlink():
    """extract must never follow a symlink that already exists in dest."""
    print("extract host symlink")
    src = os.path.join(IMG, "ext4.img")
    if not os.path.exists(src):
        print("  SKIP extract host symlink (no ext4.img)")
        return
    td = tempfile.mkdtemp(prefix="qfs_extract_host_", dir=tempfile.gettempdir())
    work = os.path.join(td, "w.img")
    out = os.path.join(td, "out")
    outside = os.path.join(td, "outside")
    try:
        shutil.copyfile(src, work)
        fs = q.open(work, writable=True).filesystem()
        try:
            fs.mkdir("/xdir")
        except Exception:
            pass
        fs.create("/xdir/pwned.txt", b"pwned")
        os.makedirs(out)
        os.makedirs(outside)
        os.symlink(outside, os.path.join(out, "xdir"))
        for overwrite in (False, True):
            try:
                fs.extract(out, overwrite=overwrite)
                check(f"extract rejects host symlink dir (overwrite={overwrite})", False,
                      "no error raised")
            except Exception as exc:
                msg = str(exc)
                check(f"extract rejects host symlink dir (overwrite={overwrite})",
                      "symlink" in msg or "not a real directory" in msg, msg[:100])
            check(f"extract did not write through host symlink (overwrite={overwrite})",
                  not os.path.exists(os.path.join(outside, "pwned.txt")))
        # A symlink at the final file path must not be opened/truncated.
        out_file = os.path.join(td, "out-file")
        outside_file = os.path.join(td, "outside-file")
        os.makedirs(out_file)
        with open(outside_file, "wb") as f:
            f.write(b"outside payload")
        os.symlink(outside_file, os.path.join(out_file, "qfs-link.txt"))
        fs.create("/qfs-link.txt", b"image payload")
        for overwrite in (False, True):
            try:
                fs.extract(out_file, overwrite=overwrite)
                check(f"extract rejects symlink file (overwrite={overwrite})", False,
                      "no error raised")
            except Exception as exc:
                check(f"extract rejects symlink file (overwrite={overwrite})",
                      "symlink" in str(exc) or "existing" in str(exc), str(exc)[:100])
        with open(outside_file, "rb") as f:
            check("extract did not write through symlink file", f.read() == b"outside payload")

        # A destination that is itself a symlink must be rejected too.
        real = os.path.join(td, "real")
        destlink = os.path.join(td, "destlink")
        os.makedirs(real)
        os.symlink(real, destlink)
        try:
            fs.extract(destlink)
            check("extract rejects symlink destination", False, "no error raised")
        except Exception as exc:
            check("extract rejects symlink destination",
                  "symlink" in str(exc) or "real directory" in str(exc), str(exc)[:100])
        check("extract symlink destination left empty", not os.listdir(real))
    finally:
        shutil.rmtree(td, ignore_errors=True)


def t_extract_no_overwrite():
    """A regular file in dest is not replaced unless overwrite=True."""
    print("extract no overwrite")
    src = os.path.join(IMG, "ext4.img")
    if not os.path.exists(src):
        print("  SKIP extract no overwrite (no ext4.img)")
        return
    td = tempfile.mkdtemp(prefix="qfs_extract_over_", dir=tempfile.gettempdir())
    work = os.path.join(td, "w.img")
    out = os.path.join(td, "out")
    try:
        shutil.copyfile(src, work)
        fs = q.open(work, writable=True).filesystem()
        fs.create("/qfs-overwrite.txt", b"image payload")
        fs.create("/qfs-other.txt", b"must not be written before preflight passes")
        os.makedirs(out)
        with open(os.path.join(out, "qfs-overwrite.txt"), "wb") as f:
            f.write(b"host payload")
        try:
            fs.extract(out)
            check("extract refuses existing regular file", False, "no error raised")
        except Exception as exc:
            check("extract refuses existing regular file",
                  "overwrite" in str(exc) or "existing" in str(exc), str(exc)[:100])
            check("extract reports preflight and no partial tree",
                  "preflight" in str(exc) and "nothing was written" in str(exc),
                  str(exc)[:160])
        check("extract preflight wrote no other file",
              not os.path.exists(os.path.join(out, "qfs-other.txt")))
        with open(os.path.join(out, "qfs-overwrite.txt"), "rb") as f:
            check("extract left existing file intact", f.read() == b"host payload")
        fs.extract(out, overwrite=True)
        with open(os.path.join(out, "qfs-overwrite.txt"), "rb") as f:
            check("extract overwrite=True replaces file", f.read() == b"image payload")
        check("extract overwrite=True writes the other file",
              os.path.exists(os.path.join(out, "qfs-other.txt")))
    finally:
        shutil.rmtree(td, ignore_errors=True)


def t_extract_image_symlink():
    """Image symlinks are refused by default; only safe relative targets pass."""
    print("extract image symlink")
    if not (_which("mkfs.ext4") and _which("debugfs")):
        print("  SKIP extract image symlink (no e2fsprogs)")
        return
    td = tempfile.mkdtemp(prefix="qfs_extract_link_", dir=tempfile.gettempdir())
    payload = os.path.join(td, "payload")
    try:
        with open(payload, "wb") as f:
            f.write(b"payload\n")
        work = os.path.join(td, "safe.img")
        if not _mkfs_ext4(work, 16 * 1024 * 1024):
            print("  SKIP extract image symlink (mkfs failed)")
            return
        _run(["debugfs", "-w", "-R", "mkdir /sub", work])
        _run(["debugfs", "-w", "-R", f"write {payload} /f1", work])
        _run(["debugfs", "-w", "-R", "symlink /sub/link ../f1", work])
        fs = q.open(work, writable=True).filesystem()
        out = os.path.join(td, "safe-out")
        os.makedirs(out)
        try:
            fs.extract(out)
            check("extract refuses image symlink by default", False, "no error raised")
        except Exception as exc:
            check("extract refuses image symlink by default",
                  "symlink" in str(exc), str(exc)[:100])
        check("extract default did not create image symlink",
              not os.path.lexists(os.path.join(out, "sub", "link")))
        fs.extract(out, allow_symlinks=True)
        link = os.path.join(out, "sub", "link")
        check("extract allows safe relative symlink", os.path.islink(link))
        check("extract safe symlink target preserved",
              os.readlink(link) == "../f1", os.readlink(link) if os.path.islink(link) else "")
        with open(os.path.join(out, "f1"), "rb") as f:
            check("extract safe symlink payload", f.read() == b"payload\n")

        for label, target in (("absolute", "/tmp/qfs_extract_escape"),
                              ("escape", "../../etc/passwd")):
            bad = os.path.join(td, f"{label}.img")
            if not _mkfs_ext4(bad, 16 * 1024 * 1024):
                continue
            _run(["debugfs", "-w", "-R", f"symlink /bad {target}", bad])
            bfs = q.open(bad, writable=True).filesystem()
            bout = os.path.join(td, f"{label}-out")
            os.makedirs(bout)
            try:
                bfs.extract(bout, allow_symlinks=True)
                check(f"extract refuses {label} symlink", False, "no error raised")
            except Exception as exc:
                check(f"extract refuses {label} symlink",
                      ("absolute" in str(exc)) if label == "absolute" else ("escape" in str(exc)),
                      str(exc)[:120])
            check(f"extract {label} symlink left no link",
                  not os.path.lexists(os.path.join(bout, "bad")))
    finally:
        shutil.rmtree(td, ignore_errors=True)


def t_extract_replace_host_symlink():
    """Image symlinks may replace host symlinks only with overwrite=True,
    and must never follow or write through the host link."""
    print("extract replace host symlink")
    if not (_which("mkfs.ext4") and _which("debugfs")):
        print("  SKIP extract replace host symlink (no e2fsprogs)")
        return
    td = tempfile.mkdtemp(prefix="qfs_extract_replace_", dir=tempfile.gettempdir())
    work = os.path.join(td, "replace.img")
    try:
        if not _mkfs_ext4(work, 16 * 1024 * 1024):
            print("  SKIP extract replace host symlink (mkfs failed)")
            return
        _run(["debugfs", "-w", "-R", "symlink /slink /usr/lib", work])
        fs = q.open(work, writable=True).filesystem()
        outside = os.path.join(td, "outside")
        with open(outside, "wb") as f:
            f.write(b"do not follow")
        for overwrite in (False, True):
            out = os.path.join(td, f"out-{overwrite}")
            os.makedirs(out)
            os.symlink(outside, os.path.join(out, "slink"))
            refused = False
            try:
                fs.extract(out, overwrite=overwrite, allow_symlinks=True,
                           allow_absolute_symlinks=True)
            except (RuntimeError, OSError) as exc:
                if overwrite:
                    raise
                refused = True
                check("host symlink refused without overwrite",
                      "preflight" in str(exc) and "existing path" in str(exc), str(exc)[:120])
            if not overwrite:
                check("overwrite=False must reject host symlink", refused)
                check("host symlink intact without overwrite",
                      os.readlink(os.path.join(out, "slink")) == outside)
            if overwrite:
                check("image symlink replaces host symlink",
                      os.path.islink(os.path.join(out, "slink"))
                      and os.readlink(os.path.join(out, "slink")) == "/usr/lib",
                      str(os.readlink(os.path.join(out, "slink")))
                      if os.path.islink(os.path.join(out, "slink")) else "not a link")
            with open(outside, "rb") as f:
                check(f"host link target untouched (overwrite={overwrite})",
                      f.read() == b"do not follow")
    finally:
        shutil.rmtree(td, ignore_errors=True)


def t_mkfs_ext4():
    print("mkfs ext4")
    td = tempfile.mkdtemp(prefix="qfs_mkfs_ext4_", dir=os.path.expanduser("~"))
    path = os.path.join(td, "disk.raw")
    try:
        img = q.mkfs(path, "ext4", size=64 << 20, label="QFS")
        fs = img.filesystem()
        check("mkfs ext4 opens", fs.kind_name == "ext4", fs.kind_name)
        check("mkfs ext4 empty root", fs.ls("/") == [])
        check("mkfs ext4 volume label", fs.info().get("volume_name") == "QFS", str(fs.info().get("volume_name")))
        fs.mkdir("/etc", mode=0o755)
        fs.write_text("/etc/hostname", "box\n")
        check("mkfs ext4 write/read", fs.read_text("/etc/hostname") == "box\n")
        fs = None
        img = None
        gc.collect()
        if _which("e2fsck"):
            rc, out = _run(["e2fsck", "-fn", path], rc=True)
            check("mkfs ext4 e2fsck clean", rc == 0, out[-120:])
    finally:
        shutil.rmtree(td, ignore_errors=True)


def t_mkfs_ext4_groups():
    print("mkfs ext4 multiple groups")
    td = tempfile.mkdtemp(prefix="qfs_mkfs_groups_", dir=os.path.expanduser("~"))
    path = os.path.join(td, "disk.raw")
    try:
        img = q.mkfs(path, "ext4", size=256 << 20, label="GROUPS")
        fs = img.filesystem()
        check("mkfs ext4 multi-group opens", fs.kind_name == "ext4")
        check("mkfs ext4 multi-group 2 groups", fs.info().get("groups") == "2", str(fs.info().get("groups")))
        fs.write_text("/hello.txt", "hello\n")
        check("mkfs ext4 multi-group write/read", fs.read_text("/hello.txt") == "hello\n")
        fs = None
        img = None
        gc.collect()
        if _which("e2fsck"):
            rc, out = _run(["e2fsck", "-fn", path], rc=True)
            check("mkfs ext4 multi-group e2fsck clean", rc == 0, out[-120:])
    finally:
        shutil.rmtree(td, ignore_errors=True)


def t_mkfs_fat():
    print("mkfs fat")
    td = tempfile.mkdtemp(prefix="qfs_mkfs_fat_", dir=os.path.expanduser("~"))
    try:
        for fstype, size, want in [
            ("fat32", 64 << 20, "FAT32"),
            ("fat16", 16 << 20, "FAT16"),
            ("fat12", 2 << 20, "FAT12"),
        ]:
            path = os.path.join(td, fstype + ".raw")
            img = q.mkfs(path, fstype, size=size, label="QFS")
            fs = img.filesystem()
            check(f"mkfs {fstype} opens", fs.info().get("type") == want,
                  str(fs.info().get("type")))
            check(f"mkfs {fstype} empty root", fs.ls("/") == [])
            check(f"mkfs {fstype} label", fs.info().get("label") == "QFS",
                  str(fs.info().get("label")))
            fs.write_text("/hello.txt", "hello\n")
            check(f"mkfs {fstype} write/read", fs.read_text("/hello.txt") == "hello\n")
            fs = None
            img = None
            gc.collect()
            if _which("fsck.fat"):
                rc, out = _run(["fsck.fat", "-n", path], rc=True)
                check(f"mkfs {fstype} fsck.fat clean", rc == 0, out[-120:])
    finally:
        shutil.rmtree(td, ignore_errors=True)


def t_mkfs_force():
    print("mkfs force")
    td = tempfile.mkdtemp(prefix="qfs_mkfs_force_", dir=os.path.expanduser("~"))
    path = os.path.join(td, "disk.raw")
    try:
        q.mkfs(path, "fat32", size=64 << 20)
        img = q.open(path, writable=True)
        try:
            img.format_fs("ext4")
        except (RuntimeError, OSError) as e:
            check("format_fs refuses existing fs", "force=True" in str(e), str(e)[:100])
        else:
            check("format_fs refuses existing fs", False, "no error")
        fs = img.format_fs("ext4", label="NEW", force=True)
        check("format_fs force replaces fs", fs.kind_name == "ext4", fs.kind_name)
        check("format_fs new label", fs.info().get("volume_name") == "NEW")
    finally:
        shutil.rmtree(td, ignore_errors=True)


def t_mkfs_cross_format():
    """Rewriting one filesystem over another must not leave the old
    superblock behind: `detect` probes EROFS/ext at 1024 before FAT at 0, so a
    stale magic makes qemu_fs hand back the previous fs and misroute writes."""
    print("mkfs cross-format rewrite")
    td = tempfile.mkdtemp(prefix="qfs_mkfs_cross_", dir=os.path.expanduser("~"))
    try:
        # ext4 -> FAT32: FAT32's 32 reserved sectors never touch offset 1024.
        path = os.path.join(td, "ext_then_fat32.raw")
        q.mkfs(path, "ext4", size=64 << 20, label="OLD")
        img = q.open(path, writable=True)
        fs = img.format_fs("fat32", force=True, label="NEW")
        check("ext4 -> fat32 returns fat32", fs.kind_name == "fat32", fs.kind_name)
        check("ext4 -> fat32 info type", fs.info().get("type") == "FAT32",
              str(fs.info().get("type")))
        check("ext4 -> fat32 label", fs.info().get("label") == "NEW",
              str(fs.info().get("label")))
        check("ext4 -> fat32 empty root", fs.ls("/") == [])
        fs.write_text("/x.txt", "x\n")
        check("ext4 -> fat32 write/read", fs.read_text("/x.txt") == "x\n")
        check("ext4 -> fat32 lists entry", [e.name for e in fs.ls("/")] == ["x.txt"],
              str([e.name for e in fs.ls("/")]))
        fs = None
        img = None
        gc.collect()
        check("ext4 -> fat32 reopen", q.open(path).filesystem().kind_name == "fat32")
        if _which("fsck.fat"):
            rc, out = _run(["fsck.fat", "-n", path], rc=True)
            check("ext4 -> fat32 fsck.fat clean", rc == 0, out[-120:])
        if _which("e2fsck"):
            rc, out = _run(["e2fsck", "-fn", path], rc=True)
            check("ext4 -> fat32 leaves no ext4 superblock",
                  "root inode" not in out and "contains a vfat file system" in out, out[-160:])

        # FAT32 -> ext4: ext4 starts at 1024, so offset 0 keeps the FAT boot.
        path = os.path.join(td, "fat32_then_ext4.raw")
        q.mkfs(path, "fat32", size=64 << 20, label="F")
        img = q.open(path, writable=True)
        fs = img.format_fs("ext4", force=True, label="E")
        check("fat32 -> ext4 returns ext4", fs.kind_name == "ext4", fs.kind_name)
        check("fat32 -> ext4 empty root", fs.ls("/") == [])
        fs.write_text("/y.txt", "y\n")
        check("fat32 -> ext4 write/read", fs.read_text("/y.txt") == "y\n")
        fs = None
        img = None
        gc.collect()
        check("fat32 -> ext4 reopen", q.open(path).filesystem().kind_name == "ext4")
        if _which("e2fsck"):
            rc, out = _run(["e2fsck", "-fn", path], rc=True)
            check("fat32 -> ext4 e2fsck clean", rc == 0, out[-160:])
        if _which("fsck.fat"):
            rc, out = _run(["fsck.fat", "-n", path], rc=True)
            check("fat32 -> ext4 leaves no FAT boot", "Both FATs" not in out, out[-120:])

        # EROFS -> FAT32: same 1024 window, different magic.
        src = os.path.join(IMG, "erofs.img")
        if os.path.exists(src):
            path = os.path.join(td, "erofs_then_fat32.raw")
            with open(path, "wb") as f:
                f.write(open(src, "rb").read())
                f.truncate(64 << 20)
            check("erofs fixture detected", q.open(path).filesystem().kind_name == "erofs")
            img = q.open(path, writable=True)
            fs = img.format_fs("fat32", force=True, label="EF")
            check("erofs -> fat32 returns fat32", fs.kind_name == "fat32", fs.kind_name)
            check("erofs -> fat32 empty root", fs.ls("/") == [])
            fs.write_text("/z.txt", "z\n")
            check("erofs -> fat32 write/read", fs.read_text("/z.txt") == "z\n")
            fs = None
            img = None
            gc.collect()
            check("erofs -> fat32 reopen", q.open(path).filesystem().kind_name == "fat32")
            if _which("fsck.fat"):
                rc, out = _run(["fsck.fat", "-n", path], rc=True)
                check("erofs -> fat32 fsck.fat clean", rc == 0, out[-120:])

        # The leading wipe is the first real write, so backup=True must fire
        # before the old image is destroyed.
        path = os.path.join(td, "backup.raw")
        q.mkfs(path, "fat32", size=64 << 20, label="BK")
        os.chmod(path, 0o600)
        src_mode = os.stat(path).st_mode & 0o777
        img = q.open(path, writable=True, backup=True)
        check("format_fs backup deferred", not os.path.exists(path + ".bak"))
        img.format_fs("ext4", force=True)
        check("format_fs backup created", os.path.exists(path + ".bak"))
        if os.path.exists(path + ".bak"):
            # The .bak follows the source mode; it is not pinned to 0600.
            check("format_fs backup keeps source mode",
                  os.stat(path + ".bak").st_mode & 0o777 == src_mode,
                  f"{oct(os.stat(path + '.bak').st_mode & 0o777)} vs {oct(src_mode)}")
            check("format_fs backup keeps old fs", q.open(path + ".bak").filesystem().kind_name == "fat32")

        path = os.path.join(td, "backup_wo.raw")
        q.mkfs(path, "fat32", size=64 << 20)
        os.chmod(path, 0o644)
        img = q.open(path, writable=True, backup=True)
        img.format_fs("ext4", force=True)
        check("format_fs backup keeps world-readable mode",
              os.stat(path + ".bak").st_mode & 0o777 == 0o644,
              oct(os.stat(path + ".bak").st_mode & 0o777))
    finally:
        shutil.rmtree(td, ignore_errors=True)


def t_mkfs_geometry():
    """Sizes and options that used to be hand-verified only."""
    print("mkfs geometry")
    td = tempfile.mkdtemp(prefix="qfs_mkfs_geo_", dir=os.path.expanduser("~"))
    try:
        for size, groups in [(1 << 20, "1"), (129 << 20, "2"), (256 << 20, "2"),
                             (1 << 30, "8"), (4 << 30, "32")]:
            path = os.path.join(td, f"ext_{size}.raw")
            img = q.mkfs(path, "ext4", size=size, label="GEO")
            fs = img.filesystem()
            label = f"{size >> 20}M" if size < (1 << 30) else f"{size >> 30}G"
            check(f"mkfs ext4 {label} opens", fs.kind_name == "ext4", fs.kind_name)
            check(f"mkfs ext4 {label} groups", fs.info().get("groups") == groups,
                  str(fs.info().get("groups")))
            fs.write_text("/f.txt", "v")
            check(f"mkfs ext4 {label} write/read", fs.read_text("/f.txt") == "v")
            fs = None
            img = None
            gc.collect()
            if _which("e2fsck"):
                rc, out = _run(["e2fsck", "-fn", path], rc=True)
                check(f"mkfs ext4 {label} e2fsck clean", rc == 0, out[-120:])

        for size, want in [(2 << 20, "FAT12"), (4 << 20, "FAT16"), (8 << 20, "FAT16"), (32 << 20, "FAT16"),
                           (128 << 20, "FAT32"), (256 << 20, "FAT32")]:
            path = os.path.join(td, f"fat_{size}.raw")
            img = q.mkfs(path, "fat", size=size, label="AUTO")
            fs = img.filesystem()
            check(f"mkfs fat {size >> 20}M auto {want}", fs.info().get("type") == want,
                  str(fs.info().get("type")))
            check(f"mkfs fat {size >> 20}M serial", int(fs.info().get("serial"), 16) != 0,
                  str(fs.info().get("serial")))
            fs.write_text("/f.txt", "v")
            check(f"mkfs fat {size >> 20}M write/read", fs.read_text("/f.txt") == "v")
            fs = None
            img = None
            gc.collect()
            if _which("fsck.fat"):
                rc, out = _run(["fsck.fat", "-n", path], rc=True)
                check(f"mkfs fat {size >> 20}M fsck.fat clean", rc == 0, out[-120:])

        # Backup superblocks/GDTs are a snapshot of the format, never refreshed
        # afterwards (same as mke2fs sparse_super). Only assert `e2fsck -b`
        # straight after formatting: count mismatches on a used image are
        # expected, not a bug -- do not "fix" them by refreshing the backups.
        path = os.path.join(td, "backup_sb.raw")
        img = q.mkfs(path, "ext4", size=4 << 30, label="BSB")
        img.filesystem()
        img = None
        gc.collect()
        if _which("e2fsck"):
            rc, out = _run(["e2fsck", "-fn", "-b", "32768", path], rc=True)
            check("mkfs ext4 backup superblock usable", rc == 0, out[-160:])

        # Smallest accepted ext4 image is one block group of one block.
        path = os.path.join(td, "tiny.raw")
        try:
            q.mkfs(path, "ext4", size=4096)
            check("mkfs ext4 below minimum rejected", False, "accepted 4096 bytes")
        except (RuntimeError, OSError) as e:
            check("mkfs ext4 below minimum rejected", "inode table" in str(e) or "too small" in str(e),
                  str(e)[:90])

        path = os.path.join(td, "bad_size.raw")
        try:
            q.mkfs(path, "ext4", size=(64 << 20) + 1)
            check("mkfs ext4 rejects unaligned size", False, "accepted")
        except (RuntimeError, OSError) as e:
            check("mkfs ext4 rejects unaligned size", "multiple of 4096" in str(e), str(e)[:90])

        # qcow2 in place: the container survives, the payload is replaced.
        path = os.path.join(td, "disk.qcow2")
        shutil.copyfile(os.path.join(IMG, "qcow2_ext4.img"), path)
        check("qcow2 fixture detected", q.open(path).filesystem().kind_name == "ext4")
        img = q.open(path, writable=True)
        fs = img.format_fs("ext4", force=True, label="QCOW")
        check("qcow2 format_fs ext4", fs.kind_name == "ext4", fs.kind_name)
        check("qcow2 format_fs label", fs.info().get("volume_name") == "QCOW",
              str(fs.info().get("volume_name")))
        fs.write_text("/q.txt", "q")
        check("qcow2 format_fs write/read", fs.read_text("/q.txt") == "q")
        fs = None
        img = None
        gc.collect()
        img = q.open(path, writable=True)
        check("qcow2 stayed qcow2", img.info().get("format") == "qcow2", str(img.info().get("format")))
        fs = img.format_fs("fat16", force=True, label="QCF")
        check("qcow2 format_fs fat16", fs.info().get("type") == "FAT16", str(fs.info().get("type")))
    finally:
        shutil.rmtree(td, ignore_errors=True)


def t_backup_lazy_sparse():
    """backup=True must not copy at open, must keep holes, and must not
    mistake a partial temp copy for a complete .bak."""
    print("backup lazy sparse")
    td = tempfile.mkdtemp(prefix="qfs_backup_", dir=tempfile.gettempdir())
    path = os.path.join(td, "sparse.raw")
    try:
        with open(path, "wb") as f:
            f.truncate(4 * 1024 * 1024 * 1024)
            f.seek(0)
            f.write(b"head")
        os.chmod(path, 0o600)
        try:
            q.open(path, format="raw", backup=True)
            check("backup requires writable", False, "no error")
        except (RuntimeError, OSError) as exc:
            check("backup requires writable", "requires writable=True" in str(exc), str(exc))
        img = q.open(path, format="raw", writable=True, backup=True)
        check("backup not created at open", not os.path.exists(path + ".bak"))
        img.write(0, b"PATCH")
        check("backup created on write", os.path.exists(path + ".bak"))
        check("backup size matches sparse source", os.path.getsize(path + ".bak") == 4 * 1024 * 1024 * 1024)
        blocks = os.stat(path + ".bak").st_blocks * 512
        check("backup preserves holes", blocks < 64 * 1024 * 1024, str(blocks))
        bak_mode = os.stat(path + ".bak").st_mode & 0o777
        check("backup preserves permission mode", bak_mode == 0o600, oct(bak_mode))
        with open(path + ".bak", "rb") as f:
            head = f.read(4)
            check("backup content is pre-write", head == b"head", repr(head))
        with open(path, "rb") as f:
            check("original has new bytes", f.read(5) == b"PATCH")
        check("no partial backup temp left", not glob.glob(path + ".bak.tmp.*"))
        img2 = q.open(path, format="raw", writable=True, backup=True)
        try:
            img2.write(0, b"X")
            check("existing backup refuses at write", False, "write succeeded")
        except (RuntimeError, OSError) as exc:
            check("existing backup refuses at write", "existing backup" in str(exc), str(exc))
    finally:
        shutil.rmtree(td, ignore_errors=True)


def t_extract_write_error_cleanup():
    """A failed file write must remove the partial file and name the path and
    byte counts instead of leaving a short file that looks complete."""
    print("extract write error cleanup")
    if not (_which("mkfs.ext4") and _which("debugfs")):
        print("  SKIP extract write error cleanup (no e2fsprogs)")
        return
    td = tempfile.mkdtemp(prefix="qfs_extract_full_", dir=tempfile.gettempdir())
    work = os.path.join(td, "full.img")
    try:
        if not _mkfs_ext4(work, 16 * 1024 * 1024):
            print("  SKIP extract write error cleanup (mkfs failed)")
            return
        payload = os.path.join(td, "payload")
        with open(payload, "wb") as f:
            f.write(b"x" * 70000)
        _run(["debugfs", "-w", "-R", f"write {payload} /big.bin", work])
        fs = q.open(work).filesystem()
        import resource
        old = resource.getrlimit(resource.RLIMIT_FSIZE)
        for overwrite in (False, True):
            out = os.path.join(td, f"out-{overwrite}")
            os.makedirs(out)
            if overwrite:
                with open(os.path.join(out, "big.bin"), "wb") as f:
                    f.write(b"OLD")
            resource.setrlimit(resource.RLIMIT_FSIZE, (40000, old[1]))
            try:
                try:
                    fs.extract(out, overwrite=overwrite)
                    check(f"extract reports file write failure (overwrite={overwrite})",
                          False, "extract succeeded")
                except (RuntimeError, OSError) as exc:
                    msg = str(exc)
                    check(f"extract reports file write failure (overwrite={overwrite})",
                          "/big.bin" in msg, msg[:160])
                    check(f"extract reports written bytes (overwrite={overwrite})",
                          "after 40000 of 70000 bytes" in msg, msg[:160])
                    if overwrite:
                        check(f"extract reports original untouched (overwrite={overwrite})",
                              "original target left untouched" in msg, msg[:160])
                    else:
                        check(f"extract reports partial cleanup (overwrite={overwrite})",
                              "partial file removed" in msg, msg[:160])
            finally:
                resource.setrlimit(resource.RLIMIT_FSIZE, old)
            target = os.path.join(out, "big.bin")
            if overwrite:
                check("extract kept old target on failed overwrite",
                      os.path.exists(target) and open(target, "rb").read() == b"OLD")
            else:
                check("extract removed the partial new file", not os.path.exists(target))
            check(f"extract left no overwrite temp (overwrite={overwrite})",
                  not glob.glob(os.path.join(out, ".qfs-tmp-*")))
    finally:
        shutil.rmtree(td, ignore_errors=True)


def t_extract_space_preflight():
    """statvfs preflight must refuse a tree larger than destination free space
    before creating the destination."""
    print("extract space preflight")
    if not (_which("mkfs.ext4") and _which("debugfs")):
        print("  SKIP extract space preflight (no e2fsprogs)")
        return
    shm = "/dev/shm"
    if not os.path.isdir(shm):
        print("  SKIP extract space preflight (no /dev/shm)")
        return
    free = shutil.disk_usage(shm).free
    if free < 16 * 1024 * 1024:
        print("  SKIP extract space preflight (shm too small)")
        return
    td = tempfile.mkdtemp(prefix="qfs_extract_space_", dir=tempfile.gettempdir())
    work = os.path.join(td, "space.img")
    dest = os.path.join(shm, f"qfs-space-{os.getpid()}")
    try:
        if not _mkfs_ext4(work, 16 * 1024 * 1024):
            print("  SKIP extract space preflight (mkfs failed)")
            return
        payload = os.path.join(td, "one")
        with open(payload, "wb") as f:
            f.write(b"x")
        _run(["debugfs", "-w", "-R", f"write {payload} /big", work])
        needed = free + 8 * 1024 * 1024
        _run(["debugfs", "-w", "-R", f"set_inode_field /big size {needed}", work])
        fs = q.open(work).filesystem()
        check("space test image logical size", fs.stat("/big").size == needed,
              str(fs.stat("/big").size))
        if os.path.exists(dest):
            shutil.rmtree(dest)
        try:
            fs.extract(dest)
            check("extract space preflight refuses", False, "extract succeeded")
        except (RuntimeError, OSError) as exc:
            msg = str(exc)
            check("extract space preflight refuses",
                  "bytes free but the tree needs" in msg and "nothing was written" in msg,
                  msg[:180])
        check("extract space preflight leaves dest absent", not os.path.exists(dest))
    finally:
        if os.path.exists(dest):
            shutil.rmtree(dest, ignore_errors=True)
        shutil.rmtree(td, ignore_errors=True)


def t_extract_traversal():
    src = os.path.join(IMG, "ext4.img")
    if not os.path.exists(src):
        print("  SKIP extract traversal (no image)")
        return
    work = os.path.join(IMG, "_extract_trav.img")
    shutil.copyfile(src, work)
    out = os.path.join(IMG, "_extract_trav_out")
    try:
        fs = q.open(work, writable=True).filesystem()
        fs.create("/evil", b"x")
        blob = bytearray(open(work, "rb").read())
        pat = b"\x04\x01evil"
        i = blob.find(pat)
        if i < 0:
            print("  SKIP extract traversal (dirent not found)")
            return
        blob[i:i + len(pat)] = b"\x07\x01../evil"
        open(work, "wb").write(blob)
        fs = q.open(work, writable=True).filesystem()
        if os.path.isdir(out):
            shutil.rmtree(out)
        os.makedirs(out)
        before = set(os.listdir(IMG))
        try:
            fs.extract(out)
            check("extract rejects ../ name", False, "no error raised")
        except Exception as exc:
            check("extract rejects ../ name", "unsafe entry name" in str(exc), str(exc)[:80])
        check("extract wrote nothing outside", set(os.listdir(IMG)) - before == set())
    finally:
        for f in (work,):
            if os.path.exists(f):
                os.remove(f)
        if os.path.isdir(out):
            shutil.rmtree(out)



def _mkfs_ext4(path, size, opts=None):
    if not _which("mkfs.ext4") or not _which("e2fsck"):
        return False
    with open(path, "wb") as f:
        f.truncate(size)
    _run(["mkfs.ext4", "-q", "-F"] + list(opts or []) + [path])
    return True


def t_ext4_uninit_groups():
    """Writing past group 0 must not hand out BLOCK_UNINIT metadata."""
    print("ext4 uninit groups")
    work = os.path.join(IMG, "_ext4_uninit.img")
    try:
        # force uninit_bg: newer e2fsprogs enable it by default, 1.46 does not
        if not _mkfs_ext4(work, 512 * 1024 * 1024, ["-O", "uninit_bg"]):
            print("  SKIP ext4 uninit groups (no mkfs.ext4/e2fsck)")
            return
        fs = q.open(work, writable=True).filesystem()
        payload = pattern(132 * 1024 * 1024, b"UNINITGRP")
        fs.create("/big.bin", payload)
        back = q.open(work, writable=True).filesystem().read_file("/big.bin")
        check("ext4 uninit write data", back == payload, str(len(back)))
        rc, out = _run(["e2fsck", "-fn", work], rc=True)
        check("ext4 uninit fsck clean", rc == 0, out[-200:])
        fs = q.open(work, writable=True).filesystem()
        fs.remove("/big.bin")
        rc, out = _run(["e2fsck", "-fn", work], rc=True)
        check("ext4 uninit fsck after delete", rc == 0, out[-200:])
    finally:
        if os.path.exists(work):
            os.remove(work)


def t_ext4_hardlink_delete():
    """Unlinking one of two links must keep the shared data blocks allocated."""
    print("ext4 hard link delete")
    work = os.path.join(IMG, "_ext4_link.img")
    try:
        if not _mkfs_ext4(work, 32 * 1024 * 1024) or not _which("debugfs"):
            print("  SKIP ext4 hard link (no mkfs.ext4/debugfs/e2fsck)")
            return
        keep = pattern(5000, b"LINKED")
        src = os.path.join(IMG, "_link_payload")
        open(src, "wb").write(keep)
        _run(["debugfs", "-w", "-R", f"write {src} /a.txt", work])
        _, out = _run(["debugfs", "-R", "stat /a.txt", work])
        ino = out.split("Inode:")[1].split()[0]
        _run(["debugfs", "-w", "-R", "ln /a.txt /b.txt", work])
        _run(["debugfs", "-w", "-R", f"sif <{ino}> links_count 2", work])
        fs = q.open(work, writable=True).filesystem()
        a, b = fs.stat("/a.txt"), fs.stat("/b.txt")
        check("ext4 hardlink same inode", a.inode == b.inode, f"{a.inode} vs {b.inode}")
        check("ext4 hardlink reads through both", fs.read_file("/a.txt") == keep and fs.read_file("/b.txt") == keep)
        fs.remove("/a.txt")
        rc, out = _run(["e2fsck", "-fn", work], rc=True)
        check("ext4 hardlink fsck after one unlink", rc == 0, out[-200:])
        check("ext4 hardlink data intact", fs.read_file("/b.txt") == keep, str(fs.read_file("/b.txt")[:8]))
        fs.remove("/b.txt")
        rc, out = _run(["e2fsck", "-fn", work], rc=True)
        check("ext4 hardlink fsck after both", rc == 0, out[-200:])
    finally:
        for f in (work, os.path.join(IMG, "_link_payload")):
            if os.path.exists(f):
                os.remove(f)


def t_ext4_xattr():
    """ext4 xattrs (e.g. security.selinux) are not exposed by the API, but a
    write must keep the ones already on the inode."""
    print("ext4 xattr preserve")
    src = os.path.join(IMG, "ext4_inline.img")
    if not os.path.exists(src) or not _which("debugfs") or not _which("e2fsck"):
        print("  SKIP ext4 xattr (no image/debugfs/e2fsck)")
        return
    label = "system_u:object_r:etc_t:s0"
    work = os.path.join(IMG, "_ext4_xattr.img")
    guard = os.path.join(IMG, "_ext4_xattr_guard.img")
    try:
        # inline_data inode: expanding it converts the tail into extents and
        # has to repack the remaining xattrs into the inode body.
        shutil.copyfile(src, work)
        _run(["debugfs", "-w", "-R", f'ea_set /small.txt security.selinux "{label}"', work])
        rc, out = _run(["debugfs", "-R", "ea_list /small.txt", work], rc=True)
        check("ext4 xattr seeded", label in out, out[-120:])
        fs = q.open(work, writable=True).filesystem()
        long_text = "x" * 3000
        fs.write_text("/small.txt", long_text)
        check("ext4 xattr inline to extents", fs.read_text("/small.txt") == long_text)
        fs = None
        gc.collect()
        rc, out = _run(["debugfs", "-R", "ea_list /small.txt", work], rc=True)
        check("ext4 xattr survives inline conversion", label in out, out[-160:])
        rc, out = _run(["e2fsck", "-fn", work], rc=True)
        check("ext4 xattr inline fsck clean", rc == 0, out[-200:])

        # Plain extent inode: overwriting the payload must leave the label.
        shutil.copyfile(src, work)
        _run(["debugfs", "-w", "-R", f'ea_set /small.txt security.selinux "{label}"', work])
        fs = q.open(work, writable=True).filesystem()
        fs.write_text("/small.txt", "short\n")
        fs = None
        gc.collect()
        rc, out = _run(["debugfs", "-R", "ea_list /small.txt", work], rc=True)
        check("ext4 xattr survives overwrite", label in out, out[-160:])
        rc, out = _run(["e2fsck", "-fn", work], rc=True)
        check("ext4 xattr overwrite fsck clean", rc == 0, out[-200:])

        # system.data lives in an external block together with another attr:
        # converting would have to drop that attr, so it must refuse instead.
        shutil.copyfile(src, guard)
        _run(["debugfs", "-w", "-R", f'ea_set /small.txt user.big "{"V" * 300}"', guard])
        _, out = _run(["debugfs", "-R", "stat /small.txt", guard])
        check("ext4 xattr block is external", "File ACL: 0" not in out, out[-160:])
        fs = q.open(guard, writable=True).filesystem()
        try:
            fs.write_text("/small.txt", "y" * 3000)
            check("ext4 xattr shared block refused", False, "converted and dropped user.big")
        except (RuntimeError, OSError) as e:
            check("ext4 xattr shared block refused", "refusing to convert" in str(e), str(e)[:110])
        fs = None
        gc.collect()
        rc, out = _run(["debugfs", "-R", "ea_list /small.txt", guard], rc=True)
        check("ext4 xattr guard keeps attrs", "user.big" in out, out[-160:])
        rc, out = _run(["e2fsck", "-fn", guard], rc=True)
        check("ext4 xattr guard fsck clean", rc == 0, out[-200:])
    finally:
        for f in (work, guard):
            if os.path.exists(f):
                os.remove(f)


def t_ext4_xattr_api():
    """list/get/set/remove across the inode body and the external block."""
    print("ext4 xattr api")
    work = os.path.join(IMG, "_xattr_api.img")
    legacy = os.path.join(IMG, "_xattr_legacy.img")
    try:
        if not _which("debugfs") or not _which("e2fsck"):
            print("  SKIP ext4 xattr api (no debugfs/e2fsck)")
            return
        q.mkfs(work, "ext4", size=32 << 20, label="XATTR")
        label = "system_u:object_r:etc_t:s0"
        fs = q.open(work, writable=True).filesystem()
        fs.write_text("/f.txt", "hi\n")
        check("xattr capability advertised", fs.supports("xattr") and fs.supports("link"))
        check("xattr api starts empty", fs.listxattr("/f.txt") == [])
        fs.setxattr("/f.txt", "security.selinux", label.encode())
        check("xattr api set", fs.listxattr("/f.txt") == ["security.selinux"])
        check("xattr api get", fs.getxattr("/f.txt", "security.selinux") == label.encode())
        fs.setxattr("/f.txt", "user.note", b"hello")
        check("xattr api two attrs",
              sorted(fs.listxattr("/f.txt")) == ["security.selinux", "user.note"])
        fs.removexattr("/f.txt", "user.note")
        check("xattr api remove", fs.listxattr("/f.txt") == ["security.selinux"])
        fs = None
        gc.collect()
        rc, out = _run(["debugfs", "-R", "ea_list /f.txt", work], rc=True)
        check("xattr api visible to e2fsprogs", label in out, out[-160:])
        rc, out = _run(["e2fsck", "-fn", work], rc=True)
        check("xattr api fsck clean", rc == 0, out[-200:])

        # Ten 200-byte values cannot fit the 92-byte inode body: they move to
        # an external block, whose e_value_offs are block-relative and whose
        # entries need a real e_hash or e2fsck rejects them.
        fs = q.open(work, writable=True).filesystem()
        for i in range(10):
            fs.setxattr("/f.txt", "user.k%02d" % i, b"A" * 200)
        fs = None
        gc.collect()
        _, out = _run(["debugfs", "-R", "stat /f.txt", work])
        check("xattr api block allocated", "File ACL: 0" not in out, out[-160:])
        rc, out = _run(["debugfs", "-R", "ea_get /f.txt user.k09", work], rc=True)
        check("xattr api block value", "AAAA" in out, out[-120:])
        rc, out = _run(["e2fsck", "-fn", work], rc=True)
        check("xattr api block fsck clean", rc == 0, out[-220:])

        fs = q.open(work, writable=True).filesystem()
        for i in range(10):
            fs.removexattr("/f.txt", "user.k%02d" % i)
        check("xattr api keeps label", fs.getxattr("/f.txt", "security.selinux") == label.encode())
        fs = None
        gc.collect()
        _, out = _run(["debugfs", "-R", "stat /f.txt", work])
        check("xattr api block freed", "File ACL: 0" in out, out[-160:])
        rc, out = _run(["e2fsck", "-fn", work], rc=True)
        check("xattr api shrink fsck clean", rc == 0, out[-200:])

        # Images formatted before 1.2.0 have no ext_attr/extra_isize bit, and
        # e2fsprogs ignores inode-body attributes without them.
        shutil.copyfile(work, legacy)
        blob = bytearray(open(legacy, "rb").read())
        for off, bit in ((0x5C, 0x8), (0x64, 0x40)):
            cur = struct.unpack_from("<I", blob, 1024 + off)[0]
            struct.pack_into("<I", blob, 1024 + off, cur & ~bit)
        open(legacy, "wb").write(bytes(blob))
        _, out = _run(["debugfs", "-R", "show_super_stats", legacy])
        check("xattr api legacy bits off", "ext_attr" not in out, out[-200:])
        fs = q.open(legacy, writable=True).filesystem()
        fs.setxattr("/f.txt", "user.late", b"v")
        check("xattr api legacy set", fs.getxattr("/f.txt", "user.late") == b"v")
        fs = None
        gc.collect()
        rc, out = _run(["debugfs", "-R", "ea_list /f.txt", legacy], rc=True)
        check("xattr api legacy upgraded", "user.late" in out, out[-160:])
        rc, out = _run(["e2fsck", "-fn", legacy], rc=True)
        check("xattr api legacy fsck clean", rc == 0, out[-200:])
    finally:
        for f in (work, legacy):
            if os.path.exists(f):
                os.remove(f)


def t_ext4_link_api():
    """Hard links created through the API: shared inode, nlink, rejections."""
    print("ext4 link api")
    work = os.path.join(IMG, "_link_api.img")
    fat = os.path.join(IMG, "_link_api_fat.img")
    try:
        if not _which("debugfs") or not _which("e2fsck"):
            print("  SKIP ext4 link api (no debugfs/e2fsck)")
            return
        q.mkfs(work, "ext4", size=32 << 20, label="LINK")
        payload = "L" * 5000
        fs = q.open(work, writable=True).filesystem()
        fs.write_text("/a.txt", payload)
        fs.link("/a.txt", "/b.txt")
        a, b = fs.stat("/a.txt"), fs.stat("/b.txt")
        check("link api same inode", a.inode == b.inode, "%s vs %s" % (a.inode, b.inode))
        check("link api reads through both",
              fs.read_text("/a.txt") == payload and fs.read_text("/b.txt") == payload)
        fs.remove("/a.txt")
        check("link api survives unlink", fs.read_text("/b.txt") == payload)
        fs = None
        gc.collect()
        _, out = _run(["debugfs", "-R", "stat /b.txt", work])
        check("link api nlink back to one", "Links: 1" in out, out[-160:])
        rc, out = _run(["e2fsck", "-fn", work], rc=True)
        check("link api fsck clean", rc == 0, out[-200:])

        fs = q.open(work, writable=True).filesystem()
        for src, dst, want in (("/b.txt", "/b.txt", "already exists"),
                               ("/nope", "/c.txt", "not found")):
            try:
                fs.link(src, dst)
                check("link api rejects " + dst, False, "no error")
            except (RuntimeError, OSError) as e:
                check("link api rejects " + dst, want in str(e), str(e)[:110])
        fs.mkdir("/d")
        try:
            fs.link("/d", "/d2")
            check("link api rejects directories", False, "no error")
        except (RuntimeError, OSError) as e:
            check("link api rejects directories", "directories" in str(e), str(e)[:110])
        fs = None
        gc.collect()

        q.mkfs(fat, "fat32", size=64 << 20, label="FATLINK")
        fs = q.open(fat, writable=True).filesystem()
        fs.write_text("/x.txt", "1")
        check("fat capability honest", not fs.supports("xattr") and not fs.supports("link"))
        for op, fn, want in (("link", lambda: fs.link("/x.txt", "/y.txt"), "not supported"),
                             ("xattr", lambda: fs.setxattr("/x.txt", "user.a", b"1"), "no extended attributes")):
            try:
                fn()
                check("fat %s refused" % op, False, "no error")
            except (RuntimeError, OSError) as e:
                check("fat %s refused" % op, want in str(e), str(e)[:110])
        fs = None
        gc.collect()
    finally:
        for f in (work, fat):
            if os.path.exists(f):
                os.remove(f)


def _ext_blockcount(path, name):
    _, out = _run(["debugfs", "-R", "stat %s" % name, path])
    for line in out.splitlines():
        if "Blockcount:" in line:
            return int(line.split("Blockcount:")[1].split()[0])
    return -1


def t_ext4_xattr_lifecycle():
    """An external xattr block must survive content writes, truncation, shrink
    and deletion without drifting i_blocks or leaking blocks."""
    print("ext4 xattr block lifecycle")
    work = os.path.join(IMG, "_xattr_life.img")
    try:
        if not _which("debugfs") or not _which("e2fsck"):
            print("  SKIP ext4 xattr lifecycle (no debugfs/e2fsck)")
            return
        q.mkfs(work, "ext4", size=32 << 20, label="LIFE")
        fs = q.open(work, writable=True).filesystem()
        fs.write_text("/f.txt", "hello\n")
        fs.setxattr("/f.txt", "user.big", b"Z" * 300)
        fs = None
        gc.collect()
        check("xattr life block allocated", _ext_blockcount(work, "/f.txt") == 16,
              str(_ext_blockcount(work, "/f.txt")))

        fs = q.open(work, writable=True).filesystem()
        fs.write_text("/f.txt", "second\n")
        fs = None
        gc.collect()
        check("xattr life overwrite keeps sectors", _ext_blockcount(work, "/f.txt") == 16,
              str(_ext_blockcount(work, "/f.txt")))
        rc, out = _run(["e2fsck", "-fn", work], rc=True)
        check("xattr life overwrite fsck clean", rc == 0, out[-200:])

        fs = q.open(work, writable=True).filesystem()
        fs.write_text("/f.txt", "")
        fs = None
        gc.collect()
        check("xattr life truncate keeps acl sectors", _ext_blockcount(work, "/f.txt") == 8,
              str(_ext_blockcount(work, "/f.txt")))
        rc, out = _run(["e2fsck", "-fn", work], rc=True)
        check("xattr life truncate fsck clean", rc == 0, out[-200:])

        fs = q.open(work, writable=True).filesystem()
        fs.write_text("/f.txt", "x" * 5000)
        fs.write_text("/f.txt", "y" * 5000)
        fs.removexattr("/f.txt", "user.big")
        fs = None
        gc.collect()
        _, out = _run(["debugfs", "-R", "stat /f.txt", work])
        check("xattr life shrink drops block", "File ACL: 0" in out, out[-160:])
        check("xattr life shrink keeps data sectors", _ext_blockcount(work, "/f.txt") == 16,
              str(_ext_blockcount(work, "/f.txt")))
        rc, out = _run(["e2fsck", "-fn", work], rc=True)
        check("xattr life shrink fsck clean", rc == 0, out[-200:])

        fs = q.open(work, writable=True).filesystem()
        fs.write_text("/h.txt", "h" * 5000)
        fs.setxattr("/h.txt", "user.big", b"Z" * 300)
        fs.link("/h.txt", "/h2.txt")
        fs.remove("/h.txt")
        fs = None
        gc.collect()
        # 5000 bytes = 2 data blocks (16 sectors) + the xattr block (8)
        check("xattr life shared link keeps block", _ext_blockcount(work, "/h2.txt") == 24,
              str(_ext_blockcount(work, "/h2.txt")))
        rc, out = _run(["e2fsck", "-fn", work], rc=True)
        check("xattr life shared link fsck clean", rc == 0, out[-200:])
        fs = q.open(work, writable=True).filesystem()
        fs.remove("/h2.txt")
        fs = None
        gc.collect()
        rc, out = _run(["e2fsck", "-fn", work], rc=True)
        check("xattr life delete frees block", rc == 0 and "bitmap differences" not in out, out[-200:])
    finally:
        if os.path.exists(work):
            os.remove(work)


def t_ext4_xattr_backup_sb():
    """Feature bits added on demand must also reach the backup superblocks."""
    print("ext4 xattr backup superblock")
    work = os.path.join(IMG, "_xattr_baksb.img")
    try:
        if not _which("debugfs") or not _which("e2fsck"):
            print("  SKIP ext4 xattr backup sb (no debugfs/e2fsck)")
            return
        q.mkfs(work, "ext4", size=256 << 20, label="BAKSB")
        blob = bytearray(open(work, "rb").read())
        bpg = struct.unpack_from("<I", blob, 1024 + 0x20)[0]
        first = struct.unpack_from("<I", blob, 1024 + 0x14)[0]
        for off in (1024, (first + bpg) * 4096):
            struct.pack_into("<I", blob, off + 0x5C, 0)
            struct.pack_into("<I", blob, off + 0x64, 0x2)
        open(work, "wb").write(bytes(blob))
        fs = q.open(work, writable=True).filesystem()
        fs.write_text("/a.txt", "1")
        fs.setxattr("/a.txt", "user.x", b"v")
        fs = None
        gc.collect()
        blob = open(work, "rb").read()
        bpg = struct.unpack_from("<I", blob, 1024 + 0x20)[0]
        first = struct.unpack_from("<I", blob, 1024 + 0x14)[0]
        ok = True
        for off in (1024, (first + bpg) * 4096):
            compat = struct.unpack_from("<I", blob, off + 0x5C)[0]
            ro = struct.unpack_from("<I", blob, off + 0x64)[0]
            ok = ok and (compat & 0x8) and (ro & 0x40)
        check("xattr backup sb upgraded", ok, str(compat) + "/" + str(ro))
        rc, out = _run(["e2fsck", "-fn", work], rc=True)
        check("xattr backup sb fsck clean", rc == 0, out[-200:])
    finally:
        if os.path.exists(work):
            os.remove(work)


def t_stream_read():
    """Range/stream reads must return exactly the bytes of the file without
    materialising it, on ext4 and FAT."""
    print("stream read")
    work = os.path.join(IMG, "_stream.img")
    fat = os.path.join(IMG, "_stream_fat.img")
    try:
        q.mkfs(work, "ext4", size=64 << 20, label="STREAM")
        payload = pattern(8 << 20, b"0123456789abcdef")
        fs = q.open(work, writable=True).filesystem()
        fs.write_file("/big.bin", payload)
        check("stream size", fs.stat("/big.bin").size == len(payload),
              str(fs.stat("/big.bin").size))
        check("stream range head", fs.read_range("/big.bin", 0, 4) == payload[:4])
        mid = (1 << 20) + 17
        check("stream range mid", fs.read_range("/big.bin", mid, 300) == payload[mid:mid + 300])
        check("stream range tail", fs.read_range("/big.bin", len(payload) - 3, 99) == payload[-3:])
        check("stream past eof", fs.read_range("/big.bin", len(payload) + 9, 16) == b"")
        with fs.open("/big.bin") as f:
            check("stream file size", f.size == len(payload), str(f.size))
            check("stream file read", f.read(8) == payload[:8] and f.tell() == 8)
            f.seek(1 << 20)
            check("stream file seek", f.read(4) == payload[(1 << 20):(1 << 20) + 4])
            f.seek(-4, 2)
            check("stream file seek end", f.read(10) == payload[-4:])
            f.seek(0)
            check("stream file chunks", b"".join(f.chunks(1 << 20)) == payload)
        got = b"".join(fs.stream("/big.bin", chunk_size=3 << 20))
        check("stream api", got == payload, str(len(got)))
        with fs.open("/big.bin") as f:
            pass
        propagated = False
        try:
            with fs.open("/big.bin") as f:
                raise ValueError("boom")
        except ValueError:
            propagated = True
        check("stream exit propagates exception", propagated)
        f = fs.open("/big.bin")
        f.seek(1 << 40)
        check("stream read past eof", f.read() == b"" and f.read(-1) == b"")
        fs = None
        gc.collect()

        q.mkfs(fat, "fat32", size=64 << 20, label="SFAT")
        payload = pattern(1 << 20, b"FATDATA!")
        fs = q.open(fat, writable=True).filesystem()
        fs.write_file("/f.bin", payload)
        check("stream fat range", fs.read_range("/f.bin", 4000, 500) == payload[4000:4500])
        check("stream fat stream", b"".join(fs.stream("/f.bin", chunk_size=100000)) == payload)
        fs = None
        gc.collect()
    finally:
        for f in (work, fat):
            if os.path.exists(f):
                os.remove(f)


def t_stream_write():
    """Streaming write API: fs.open(path, "wb").write(chunk) on ext4, FAT32 and
    NTFS, including large multi-chunk payloads, overwrites, resident NTFS
    files, abort/drop cleanup, CLI put, and fsck cleanliness on ext4."""
    print("stream write")
    import tempfile
    td = tempfile.mkdtemp(prefix="qfs_stream_write_")
    ext = os.path.join(td, "ext.img")
    fat = os.path.join(td, "fat.img")
    ntfs = os.path.join(td, "ntfs.img")
    try:
        def feed(f, data, sizes):
            off = 0
            i = 0
            while off < len(data):
                n = sizes[i % len(sizes)]
                i += 1
                chunk = data[off:off + n]
                got = f.write(chunk)
                check("stream write returns count", got == len(chunk),
                      f"{got} vs {len(chunk)}")
                if got != len(chunk):
                    return
                off += len(chunk)

        # ---- ext4 ----
        q.mkfs(ext, "ext4", size=64 << 20, label="STREAM")
        fs = q.open(ext, writable=True).filesystem()
        payload = pattern((4 << 20) + 12345, b"STREAMWR")
        with fs.open("/big.bin", "wb") as f:
            check("stream write wb repr", "wb" in repr(f), repr(f))
            feed(f, payload, [1, 2, 3, 4095, 4096, 4097, 65536, 300000, 1 << 20])
            check("stream write tell", f.tell() == len(payload), str(f.tell()))
            check("stream write size", f.size == len(payload), str(f.size))
        check("stream write ext bytes", fs.read_file("/big.bin") == payload)
        check("stream write ext stat", fs.stat("/big.bin").size == len(payload))
        with fs.open("/big.bin") as f:
            check("stream write ext reader", f.read(32) == payload[:32])
        # bytes-like inputs (bytearray/memoryview) and large single write calls
        with fs.open("/views.bin", "wb") as f:
            arr = bytearray(b"bytearray-data")
            check("stream write bytearray", f.write(arr) == len(arr))
            mv = memoryview(b"-mv")
            check("stream write memoryview", f.write(mv) == len(mv))
            check("stream write big memoryview", f.write(memoryview(payload)) == len(payload))
            try:
                f.chunks(4096)
                ro_ok = False
            except (RuntimeError, OSError):
                ro_ok = True
            check("stream write chunks rejected", ro_ok)
        check("stream write views bytes",
              fs.read_file("/views.bin") == b"bytearray-data-mv" + payload)
        # legacy positional follow flag still accepted
        with fs.open("/big.bin", False) as f:
            check("stream open legacy positional follow", f.read(16) == payload[:16])
        # overwrite larger file with a smaller one; old blocks must be freed
        with fs.open("/big.bin", "wb") as f:
            f.write(b"smaller")
        check("stream write ext overwrite", fs.read_file("/big.bin") == b"smaller")
        # empty file
        with fs.open("/empty.bin", "wb"):
            pass
        check("stream write ext empty", fs.read_file("/empty.bin") == b"")
        # context-manager exception aborts and leaves the truncated file empty
        aborted = False
        try:
            with fs.open("/abort.bin", "wb") as f:
                f.write(b"x" * (2 << 20) + b"tail")
                raise ValueError("abort")
        except ValueError:
            aborted = True
        check("stream write exit propagates", aborted)
        check("stream write abort leaves empty", fs.read_file("/abort.bin") == b"")
        # dropping an open writer without close also aborts
        f = fs.open("/drop.bin", "wb")
        f.write(b"z" * (2 << 20))
        del f
        gc.collect()
        check("stream write drop aborts", fs.read_file("/drop.bin") == b"")
        # file-like misuse errors
        wr = fs.open("/mode.bin", "wb")
        check("stream write on wb", wr.write(b"mode") == 4)
        try:
            wr.read(1)
            ro_ok = False
        except (RuntimeError, OSError):
            ro_ok = True
        check("stream write read rejected", ro_ok)
        wr.close()
        check("stream write close commit", fs.read_file("/mode.bin") == b"mode")
        rd = fs.open("/mode.bin")
        try:
            rd.write(b"x")
            ro_ok = False
        except (RuntimeError, OSError):
            ro_ok = True
        check("stream read write rejected", ro_ok)
        try:
            fs.open("/mode.bin", "ab")
            ro_ok = False
        except ValueError:
            ro_ok = True
        check("stream unsupported mode rejected", ro_ok)
        fs = None
        gc.collect()
        # CLI put paths (separate handle: reopen afterwards)
        src = os.path.join(td, "cli_src.bin")
        with open(src, "wb") as f:
            f.write(payload)
        try:
            import qemu_fs_cli.cli as climod
            import contextlib, io
            with contextlib.redirect_stdout(io.StringIO()):
                climod.main(["put", ext, src, "/cli.bin"])
            fs = q.open(ext).filesystem()
            check("stream cli put", fs.read_file("/cli.bin") == payload)
            fs = None
            gc.collect()
        except ImportError:
            pass
        binp = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))),
                            "target", "release", "qemu-fs")
        if os.path.exists(binp):
            ext_rust = os.path.join(td, "ext_rust.img")
            q.mkfs(ext_rust, "ext4", size=64 << 20, label="STRUST")
            rc, out = _run([binp, "put", ext_rust + ":/binary.bin", src], rc=True)
            fs = q.open(ext_rust).filesystem()
            check("stream rust cli put", rc == 0 and fs.read_file("/binary.bin") == payload,
                  out[-160:])
            fs = None
            gc.collect()
        # mode/mtime can still be applied after streaming
        fs = q.open(ext, writable=True).filesystem()
        with fs.open("/meta.bin", "wb") as f:
            f.write(b"meta")
        fs.set_meta("/meta.bin", mode=0o600, mtime=1700000000)
        st = fs.stat("/meta.bin")
        check("stream write meta", (st.mode & 0o7777) == 0o600 and
              st.mtime == "2023-11-14 22:13:20 UTC",
              f"{st.mode:o} {st.mtime}")
        fs = None
        gc.collect()
        if _which("e2fsck"):
            rc, out = _run(["e2fsck", "-fn", ext], rc=True)
            check("stream write ext fsck clean", rc == 0, out[-220:])

        # ---- FAT32 ----
        q.mkfs(fat, "fat32", size=64 << 20, label="SFAT")
        ffs = q.open(fat, writable=True).filesystem()
        fpay = pattern((3 << 20) + 777, b"FATSTREAM")
        with ffs.open("/f.bin", "wb") as f:
            feed(f, fpay, [7, 511, 512, 513, 7777, 65537, 1 << 20])
        check("stream write fat bytes", ffs.read_file("/f.bin") == fpay)
        with ffs.open("/f.bin", "wb") as f:
            f.write(b"fat")
        check("stream write fat overwrite", ffs.read_file("/f.bin") == b"fat")
        with ffs.open("/fempty.bin", "wb"):
            pass
        check("stream write fat empty", ffs.read_file("/fempty.bin") == b"")
        try:
            with ffs.open("/fabort.bin", "wb") as f:
                f.write(b"q" * (1 << 20) + b"tail")
                raise ValueError("abort")
        except ValueError:
            pass
        check("stream write fat abort", ffs.read_file("/fabort.bin") == b"")
        # long name and subdirectory
        ffs.mkdir("/sub")
        with ffs.open("/sub/streamed long file name.bin", "wb") as f:
            f.write(b"subdir")
        check("stream write fat subdir", ffs.read_file("/sub/streamed long file name.bin") == b"subdir")
        ffs = None
        gc.collect()

        # ---- NTFS ----
        if os.path.exists(os.path.join(IMG, "ntfs.img")):
            shutil.copyfile(os.path.join(IMG, "ntfs.img"), ntfs)
            nfs = q.open(ntfs, writable=True).filesystem()
            # resident sizes: empty, 1 byte, exactly 700, and 701 (spills out)
            for name, data in (("nempty.bin", b""), ("n1.bin", b"x"),
                               ("n700.bin", pattern(700, b"N700")),
                               ("n701.bin", pattern(701, b"N701"))):
                with nfs.open("/" + name, "wb") as f:
                    feed(f, data, [1, 13, 100, 1000])
                check("stream write ntfs resident " + name,
                      nfs.read_file("/" + name) == data)
            npay = pattern((2 << 20) + 1234, b"NTFSSTREAM")
            with nfs.open("/nbig.bin", "wb") as f:
                feed(f, npay, [1, 4095, 4096, 4097, 33333, 1 << 20])
            check("stream write ntfs bytes", nfs.read_file("/nbig.bin") == npay)
            check("stream write ntfs stat", nfs.stat("/nbig.bin").size == len(npay))
            # hard link: overwriting through one name keeps both links and refreshes keys
            nfs.link("/nbig.bin", "/nbig_link.bin")
            npay2 = pattern((1 << 20) + 99, b"NTFSNEW")
            with nfs.open("/nbig.bin", "wb") as f:
                feed(f, npay2, [4097, 100000])
            check("stream write ntfs overwrite", nfs.read_file("/nbig.bin") == npay2)
            check("stream write ntfs hardlink reads", nfs.read_file("/nbig_link.bin") == npay2)
            nfs.link("/nbig.bin", "/nbig_link2.bin")
            npay3 = b"tiny"
            with nfs.open("/nbig.bin", "wb") as f:
                f.write(npay3)
            check("stream write ntfs shrink both links",
                  nfs.read_file("/nbig_link2.bin") == npay3 and
                  nfs.stat("/nbig.bin").size == len(npay3))
            # 700 bytes with two hard links do not fit in the 1 KiB MFT record
            # as a resident $DATA attribute; finish must fall back to nonresident
            with nfs.open("/n700hl.bin", "wb"):
                pass
            nfs.link("/n700hl.bin", "/n700hl2.bin")
            hlpay = pattern(700, b"N700HL")
            with nfs.open("/n700hl.bin", "wb") as f:
                feed(f, hlpay, [333])
            check("stream write ntfs 700 fallback original",
                  nfs.read_file("/n700hl.bin") == hlpay)
            check("stream write ntfs 700 fallback link",
                  nfs.read_file("/n700hl2.bin") == hlpay and
                  nfs.stat("/n700hl2.bin").size == 700)
            try:
                with nfs.open("/nabort.bin", "wb") as f:
                    f.write(b"w" * (2 << 20) + b"end")
                    raise ValueError("abort")
            except ValueError:
                pass
            check("stream write ntfs abort", nfs.read_file("/nabort.bin") == b"")
            nfs = None
            gc.collect()
            # reopen from a fresh handle: directory index and MFT must be valid
            nfs2 = q.open(ntfs, writable=True).filesystem()
            check("stream write ntfs reopen", nfs2.read_file("/nbig_link.bin") == b"tiny")
            check("stream write ntfs reopen resident", nfs2.read_file("/n701.bin") == pattern(701, b"N701"))
            nfs2 = None
            gc.collect()
        else:
            print("  SKIP stream write ntfs (no ntfs.img)")
    finally:
        shutil.rmtree(td, ignore_errors=True)


def t_squashfs():
    """SquashFS 4.0 read-only: all four compressors, fragments/no fragments,
    300-entry directory, long names, sparse blocks, hard/symbolic links."""
    print("squashfs")
    hello = b"Hello from squashfs\n" * 8
    big = pattern(400000, b"SQFSBIG")
    long_name = "/long_" + "n" * 180 + ".txt"
    cases = [("sq_gzip.img", "gzip"), ("sq_xz.img", "xz"),
             ("sq_lz4.img", "lz4"), ("sq_zstd.img", "zstd"),
             ("sq_nofrag.img", "xz")]
    for name, comp in cases:
        try:
            fs = q.open(os.path.join(IMG, name)).filesystem()
        except (RuntimeError, OSError) as e:
            check(name + " open", False, str(e))
            continue
        check(name + " kind", fs.kind_name == "squashfs", fs.kind_name)
        check(name + " compression", comp in fs.info()["compression"],
              fs.info()["compression"])
        check(name + " hello", fs.read_file("/hello.txt") == hello)
        check(name + " big", fs.read_file("/big.txt") == big)
        check(name + " range", fs.read_range("/big.txt", 65530, 20) == big[65530:65550])
        check(name + " nested", fs.read_file("/sub/nested.bin") == pattern(100000, b"NESTED"))
        check(name + " empty", fs.read_file("/empty.txt") == b"")
        sp = fs.read_file("/sparse.bin")
        check(name + " sparse size", len(sp) == 201000, str(len(sp)))
        check(name + " sparse zeros", sp[1000:200000] == b"\0" * 199000 and sp[200000:200100] == b"B" * 100)
        check(name + " many", len(fs.ls("/many")) == 300, str(len(fs.ls("/many"))))
        check(name + " long name", fs.read_file(long_name) == b"long name")
        check(name + " symlink", fs.readlink("/link") == "hello.txt" and fs.stat("/link").is_symlink)
        check(name + " hardlink", fs.read_file("/hard.txt") == hello)
        check(name + " mode", fs.stat("/hello.txt").mode & 0o7777 == 0o644,
              oct(fs.stat("/hello.txt").mode))
        check(name + " readonly", fs.writable() is False)
        try:
            fs.write_file("/nope", b"x")
        except (RuntimeError, OSError):
            pass
        else:
            check(name + " write rejected", False)

def t_squashfs_xattr():
    print("squashfs xattr")
    fs = q.open(os.path.join(IMG, "sq_xattr.img")).filesystem()
    caps = fs.capabilities()
    check("sq xattr capability", caps.get("xattr") is True, str(caps))
    check("sq xattr info count", fs.info().get("xattrs") == "3", str(fs.info()))
    check("sq xattr file names",
          sorted(fs.listxattr("/x.txt")) == ["user.bin", "user.color", "user.empty"],
          str(fs.listxattr("/x.txt")))
    check("sq xattr color", fs.getxattr("/x.txt", "user.color") == b"blue")
    check("sq xattr binary", fs.getxattr("/x.txt", "user.bin") == b"\x00\x01\xff\x80")
    check("sq xattr empty", fs.getxattr("/x.txt", "user.empty") == b"")
    check("sq xattr shared", fs.getxattr("/same.txt", "user.color") == b"blue")
    check("sq xattr long", fs.getxattr("/same.txt", "user.long") == b"L" * 4000)
    check("sq xattr dir", fs.getxattr("/dir", "user.dir") == b"yes")
    check("sq xattr symlink none", fs.listxattr("/link") == [])
    try:
        fs.getxattr("/x.txt", "user.missing")
    except (RuntimeError, OSError) as e:
        check("sq xattr missing name errors", "missing" in str(e).lower() or "no such" in str(e).lower(), str(e)[:90])
    else:
        check("sq xattr missing name errors", False, "no error")
    try:
        fs.setxattr("/x.txt", "user.new", b"v")
    except (RuntimeError, OSError) as e:
        check("sq xattr read-only set rejected", "read-only" in str(e), str(e)[:80])
    else:
        check("sq xattr read-only set rejected", False, "no error")


def t_exfat():
    print("exfat")
    path = os.path.join(IMG, "exfat.img")
    if not os.path.exists(path):
        print("  SKIP exfat (no exfat.img)")
        return
    fs = q.open(path).filesystem()
    check("exfat kind", fs.kind_name == "exfat", fs.kind_name)
    info = fs.info()
    check("exfat label", info.get("volume_label") == "TESTVOL", str(info))
    check("exfat cluster", info.get("cluster_size") == "4096", str(info))
    caps = fs.capabilities()
    check("exfat read-only caps",
          caps.get("write") is False and caps.get("remove") is False and
          caps.get("rename") is False and caps.get("xattr") is False, str(caps))
    names = {e.name for e in fs.ls("/")}
    check("exfat root entries", {"hello.txt", "contig.bin", "big.bin", "uninit.bin",
                                 "empty.txt", "CaseFile.TXT", "readonly.txt", "subdir"}.issubset(names),
          str(sorted(names)))
    hello = b"Hello from exFAT!\n"
    check("exfat hello", fs.read_file("/hello.txt") == hello,
          str(fs.read_file("/hello.txt")[:30]))
    contig = (b"CONTIGUOUS-EXFAT-" * 400)[:7000]
    check("exfat NoFatChain contiguous", fs.read_file("/contig.bin") == contig)
    big = bytes((i * 37 + 11) & 0xFF for i in range(10000))
    check("exfat fragmented chain", fs.read_file("/big.bin") == big)
    uninit = fs.read_file("/uninit.bin")
    check("exfat ValidDataLength", len(uninit) == 8192 and uninit[:4096] == b"V" * 4096 and uninit[4096:] == b"\0" * 4096)
    check("exfat empty", fs.read_file("/empty.txt") == b"")
    case_f = b"Case insensitive lookup works\n"
    check("exfat case-insensitive", fs.read_file("/casefile.txt") == case_f and
          fs.read_file("/CASEFILE.TXT") == case_f)
    check("exfat readonly content", fs.read_file("/readonly.txt").strip() == b"read only file")
    uni = "你好 exFAT 世界\n".encode("utf-8")
    check("exfat unicode name", fs.read_file("/中文 文件.txt") == uni)
    long_name = "/Long Unicode 文件名_测试_0123456789.txt"
    check("exfat long unicode name", fs.read_file(long_name) == b"long unicode filename\n")
    check("exfat nested", fs.read_file("/subdir/nested.txt") == b"nested file content\n" and
          fs.read_file("/subdir/deeper/deep.txt") == b"deep file content\n")
    check("exfat stat", fs.stat("/hello.txt").size == len(hello) and not fs.stat("/hello.txt").is_dir)
    check("exfat range", fs.read_range("/big.bin", 5000, 16) == big[5000:5016])
    try:
        fs.write_file("/x.txt", b"x")
    except (RuntimeError, OSError) as e:
        check("exfat write rejected", "read-only" in str(e), str(e)[:70])
    else:
        check("exfat write rejected", False, "no error")


def _build_lvm_fs(path):
    """Build a raw LVM2 PV whose root LV holds a fresh 2 MiB ext4 image."""
    import make_lvm as ml
    td = tempfile.mkdtemp(prefix="qfs_lvmfs_")
    try:
        ext = os.path.join(td, "ext4.img")
        q.mkfs(ext, "ext4", size=2 << 20, label="LVFS")
        with open(ext, "rb") as f:
            data = f.read()
    finally:
        shutil.rmtree(td, ignore_errors=True)
    count = len(data) // ml.EXTENT_BYTES
    pv_id = "1234567890abcdef1234567890abcdef"
    pv_size = 4 << 20
    pe_fill = {i: data[i * ml.EXTENT_BYTES:(i + 1) * ml.EXTENT_BYTES] for i in range(count)}
    text = ml.metadata_text(
        "vgfs", [("pv0", pv_id, pv_size, ml.PE_START_SECTORS, 768)],
        [("root", "fedcba0987654321fedcba0987654321", ["READ", "WRITE", "VISIBLE"],
          [(0, count, "striped", 1, [("pv0", 0)])])])
    with open(path, "wb") as f:
        f.write(ml.build_pv(pv_size, pv_id, text, pe_fill=pe_fill))
    return path


def t_lvm():
    print("lvm2 scan")
    import make_lvm as ml
    td = None
    src = IMG
    if not os.path.exists(os.path.join(src, "lvm.img")):
        td = tempfile.mkdtemp(prefix="qfs_lvm_")
        ml.make_lvm_images(td)
        src = td
    try:
        img = q.open(os.path.join(src, "lvm.img"))
        vols = img.logical_volumes()
        check("lvm alias", [v.name for v in img.lvm_volumes()] == [v.name for v in vols])
        by = {v.name: v for v in vols}
        check("lvm lv names", sorted(by) == ["linear", "root", "simple", "striped2", "thinlv"], str(sorted(by)))
        root = by["root"]
        check("lvm root meta",
              root.vg == "vgtest" and root.size == 20480 and root.available and
              root.uuid == "111111-1111-1111-1111-1111-1111-111111" and
              root.status == ["READ", "WRITE", "VISIBLE"], root.info())
        check("lvm root info", root.info()["available"] == "true" and root.info()["lv"] == "root", str(root.info()))
        ro = root.open()
        check("lvm root segments",
              ro.size == 20480 and ro.read(0, 8) == b"PE0000-P" and
              ro.read(3 * 4096, 8) == b"PE0010-P" and ro.read(4 * 4096, 8) == b"PE0011-P")
        simple = by["simple"].open()
        check("lvm simple", simple.size == 8192 and simple.read(0, 7) == b"PE0020-" and
              simple.read(4096, 7) == b"PE0021-")
        linear = by["linear"].open()
        check("lvm linear", linear.size == 4096 and linear.read(0, 7) == b"PE0024-")
        check("lvm thin unsupported", not by["thinlv"].available and
              "thin" in (by["thinlv"].reason or ""), str(by["thinlv"].reason))
        check("lvm striped2 unsupported", not by["striped2"].available and
              "stripe_count 2" in (by["striped2"].reason or ""), str(by["striped2"].reason))
        try:
            by["thinlv"].open()
        except (RuntimeError, OSError) as e:
            check("lvm unavailable open errors", "not readable" in str(e), str(e)[:80])
        else:
            check("lvm unavailable open errors", False, "opened")
        # wrapped MDA text
        wrap = q.open(os.path.join(src, "lvm_wrap.img")).logical_volumes()
        wr = {v.name: v for v in wrap}["root"].open()
        check("lvm wrapped metadata", wr.read(0, 7) == b"PE0000-" and wr.read(3 * 4096, 7) == b"PE0010-")
        # MBR with two PVs in one VG
        mbr = q.open(os.path.join(src, "lvm_mbr.img"))
        mparts = mbr.partitions()
        check("lvm mbr partition kinds", len(mparts) == 2 and all(p.kind == "Linux LVM" for p in mparts),
              str([(p.kind, p.start) for p in mparts]))
        mvols = mbr.logical_volumes()
        check("lvm mbr span name", [v.name for v in mvols] == ["span"], str([v.name for v in mvols]))
        span = mvols[0]
        check("lvm mbr span meta", span.available and span.size == 12288, span.info())
        so = span.open()
        check("lvm mbr span data", so.read(0, 7) == b"PE0000-" and
              so.read(2 * 4096, 7) == b"PE0101-")
        # GPT partition with Linux LVM type GUID
        gpt = q.open(os.path.join(src, "lvm_gpt.img"))
        gparts = gpt.partitions()
        check("lvm gpt partition kind",
              len(gparts) == 1 and gparts[0].kind == "Linux LVM" and gparts[0].label == "LVM PV",
              str([(p.kind, p.label) for p in gparts]))
        groots = [v for v in gpt.logical_volumes() if v.name == "root"]
        check("lvm gpt root", len(groots) == 1 and groots[0].available, str(groots))
        go = groots[0].open()
        check("lvm gpt segment fill", go.read(0, 7) == b"PE0000-" and
              go.read(3 * 4096, 7) == b"PE0010-" and go.read(4 * 4096, 7) == b"PE0011-")
        # A filesystem stored inside an LV is readable through LvmVolume.filesystem()
        work = os.path.join(tempfile.mkdtemp(prefix="qfs_lvm2_"), "vgfs.img")
        try:
            _build_lvm_fs(work)
            lvf = q.open(work)
            lv = lvf.logical_volumes()[0]
            check("lvm lv ext4 metadata",
                  lv.vg == "vgfs" and lv.name == "root" and lv.available and lv.size == 2 << 20, lv.info())
            fs = lv.filesystem()
            check("lvm lv ext4 filesystem", fs.kind_name == "ext4" and fs.ls("/") == [])
            fs2 = lv.open().filesystem()
            check("lvm lv open filesystem", fs2.kind_name == "ext4")
        finally:
            shutil.rmtree(os.path.dirname(work), ignore_errors=True)
    finally:
        if td:
            shutil.rmtree(td, ignore_errors=True)


def t_ext4_rename_truncate():
    print("ext4 rename/chmod/truncate")
    import shutil as _sh
    td = tempfile.mkdtemp(prefix="qfs_ext4ops_")
    try:
        work = os.path.join(td, "ext4.img")
        _sh.copyfile(os.path.join(IMG, "ext4.img"), work)
        fs = q.open(work, writable=True).filesystem()
        caps = fs.capabilities()
        check("ext4 op capabilities",
              caps.get("rename") is True and caps.get("truncate") is True and
              caps.get("chmod") is True, str(caps))
        orig = fs.read_file("/big.bin")
        fs.truncate("/big.bin", 10000)
        check("ext4 truncate down", fs.read_file("/big.bin") == orig[:10000])
        fs.truncate("/big.bin", 70000)
        up = fs.read_file("/big.bin")
        check("ext4 truncate sparse grow",
              len(up) == 70000 and up[:10000] == orig[:10000] and up[10000:] == b"\0" * 60000)
        fs.truncate("/big.bin", 0)
        check("ext4 truncate to zero", fs.read_file("/big.bin") == b"")
        payload = bytes(range(256)) * 300
        fs.write_file("/new.bin", payload)
        fs.truncate("/new.bin", 5000)
        check("ext4 truncate new file", fs.read_file("/new.bin") == payload[:5000])
        fs.truncate("/new.bin", 9000)
        grown = fs.read_file("/new.bin")
        check("ext4 grow new file", grown[:5000] == payload[:5000] and grown[5000:] == b"\0" * 4000)
        # rename same/cross directory and directory moves
        fs.rename("/hello.txt", "/hi.txt")
        check("ext4 rename same dir", not fs.exists("/hello.txt") and fs.exists("/hi.txt"))
        fs.rename("/hi.txt", "/etc/hi2.txt")
        check("ext4 rename cross dir", fs.exists("/etc/hi2.txt") and fs.read_file("/etc/hi2.txt").startswith(b"Hello"))
        fs.mkdir("/a"); fs.mkdir("/b"); fs.mkdir("/a/sub")
        fs.write_file("/a/f.txt", b"abc" * 1000); fs.write_file("/a/sub/g.txt", b"gg")
        fs.rename("/a", "/b/moved")
        check("ext4 rename directory", not fs.exists("/a") and
              fs.read_file("/b/moved/f.txt") == b"abc" * 1000 and
              fs.read_file("/b/moved/sub/g.txt") == b"gg")
        try:
            fs.rename("/b", "/b/moved/x")
        except (RuntimeError, OSError) as e:
            check("ext4 rename into itself rejected", "itself" in str(e), str(e)[:80])
        else:
            check("ext4 rename into itself rejected", False, "succeeded")
        fs.write_file("/f1", b"111"); fs.write_file("/f2", b"2222")
        fs.rename("/f1", "/f2")
        check("ext4 rename overwrite file", not fs.exists("/f1") and fs.read_file("/f2") == b"111")
        fs.mkdir("/d1"); fs.mkdir("/d2"); fs.write_file("/d1/x", b"x")
        fs.rename("/d1", "/d2")
        check("ext4 rename overwrite empty dir", not fs.exists("/d1") and fs.read_file("/d2/x") == b"x")
        fs.mkdir("/d3"); fs.mkdir("/d2/sub"); fs.write_file("/d2/sub/y", b"y")
        try:
            fs.rename("/d3", "/d2")
        except (RuntimeError, OSError) as e:
            check("ext4 rename nonempty dir rejected", "not empty" in str(e), str(e)[:80])
        else:
            check("ext4 rename nonempty dir rejected", False, "succeeded")
        try:
            fs.rename("/f2", "/d2")
        except (RuntimeError, OSError) as e:
            check("ext4 rename type mismatch rejected", "directory with a file" in str(e), str(e)[:90])
        else:
            check("ext4 rename type mismatch rejected", False, "succeeded")
        # metadata
        fs.chmod("/f2", 0o600)
        fs.set_meta("/f2", mtime=1700000000)
        st = fs.stat("/f2")
        check("ext4 chmod/set_meta", st.mode & 0o7777 == 0o600 and str(st.mtime).startswith("2023-11-14"),
              (oct(st.mode), st.mtime))
        fs.chmod("/d2", 0o700)
        check("ext4 chmod dir", fs.stat("/d2").mode & 0o7777 == 0o700)
        # inline_data image small file operations
        iwork = os.path.join(td, "inline.img")
        _sh.copyfile(os.path.join(IMG, "ext4_inline.img"), iwork)
        ifs = q.open(iwork, writable=True).filesystem()
        if ifs.writable():
            ifs.truncate("/small.txt", 7)
            check("ext4 inline truncate", ifs.read_file("/small.txt") == b"inline ")
            ifs.truncate("/small.txt", 50)
            got = ifs.read_file("/small.txt")
            check("ext4 inline grow", len(got) == 50 and got[:7] == b"inline " and got[7:] == b"\0" * 43)
            ifs.rename("/small.txt", "/renamed.txt")
            check("ext4 inline rename", not ifs.exists("/small.txt") and ifs.read_file("/renamed.txt")[:7] == b"inline ")
        # external e2fsck check
        e2 = _which("e2fsck") or ("/usr/sbin/e2fsck" if os.path.exists("/usr/sbin/e2fsck") else None)
        if e2:
            rc, out = _run([e2, "-fn", work], rc=True)
            check("ext4 ops e2fsck clean", rc == 0, out[-200:])
            if ifs.writable():
                rc, out = _run([e2, "-fn", iwork], rc=True)
                check("ext4 inline ops e2fsck clean", rc == 0, out[-200:])
    finally:
        _sh.rmtree(td, ignore_errors=True)



def _ntfs_raw_ea_entries(raw, number):
    """Parse $EA entries from the independent _NtfsRaw reader."""
    rec = raw.record(number)
    ea = next((a for a in rec["attrs"] if a["kind"] == 0xe0 and a["name"] == ""), None)
    if ea is None:
        return []
    if ea["nonres"]:
        data = raw._read_runs(ea["runs"], 0, ea["real_size"])
    else:
        data = ea["value"]
    out = []
    pos = 0
    while pos + 8 <= len(data):
        nxt = struct.unpack_from("<I", data, pos)[0]
        nl, vl = data[pos + 5], struct.unpack_from("<H", data, pos + 6)[0]
        if nxt <= 0 or pos + nxt > len(data):
            break
        name = data[pos + 8:pos + 8 + nl].decode("ascii", "replace")
        val = data[pos + 8 + nl + 1:pos + 8 + nl + 1 + vl]
        out.append((name, val))
        pos += nxt
    return out


def t_ntfs_180():
    """1.8.0: complete NTFS write support (truncate/sparse, hard links,
    symlink reparse points, timestamps, ADS, EAs) verified through the Python
    API, raw MFT/index parsing, CLI and ntfs-3g tools."""
    print("ntfs complete read/write (1.8.0)")
    src = os.path.join(IMG, "ntfs.img")
    if not os.path.exists(src):
        print("  SKIP ntfs 1.8.0 (no ntfs.img)")
        return
    td = tempfile.mkdtemp(prefix="qfs_180_ntfs_")
    try:
        work = os.path.join(td, "ntfs.img")
        shutil.copyfile(src, work)
        fs = q.open(work, writable=True).filesystem()
        caps = fs.capabilities()
        check("180 ntfs capabilities",
              all(caps.get(k) is True for k in
                  ("create", "mkdir", "remove", "rename", "truncate", "symlink", "mtime", "xattr", "link"))
              and caps.get("chmod") is False, str(caps))
        check("180 ntfs supports ops",
              all(fs.supports(k) for k in ("truncate", "symlink", "mtime", "xattr", "link")))

        # ---- timestamps on files, directories and through hard links ----
        fs.create("/mt.txt", b"m", mtime=1700000000)
        fs.mkdir("/mt_dir", mtime=1700000100)
        check("180 ntfs create mtime",
              fs.stat("/mt.txt").mtime == "2023-11-14 22:13:20 UTC", fs.stat("/mt.txt").mtime)
        check("180 ntfs mkdir mtime",
              fs.stat("/mt_dir").mtime == "2023-11-14 22:15:00 UTC", fs.stat("/mt_dir").mtime)
        fs.create("/mt_dir/child", b"c")
        fs.set_meta("/mt_dir", None, 1700000200)
        dirent = [e for e in fs.ls("/") if e.name == "mt_dir"]
        check("180 ntfs dir set_meta keeps dir entry",
              fs.stat("/mt_dir").is_dir and fs.stat("/mt_dir").mtime == "2023-11-14 22:16:40 UTC"
              and bool(dirent) and dirent[0].is_dir,
              f"{fs.stat('/mt_dir').mtime} {[(e.name, e.is_dir) for e in dirent]}")
        fs.set_meta("/mt_dir/child", None, 1700000300)
        fs.rename("/mt_dir", "/mt_dir2")
        check("180 ntfs renamed dir still dir",
              fs.stat("/mt_dir2").is_dir and fs.read_file("/mt_dir2/child") == b"c")
        fs.set_meta("/", None, 1700000400)
        check("180 ntfs root mtime",
              fs.stat("/").mtime == "2023-11-14 22:20:00 UTC" and fs.exists("/mt.txt"))

        # ---- truncate / sparse / zero-fill ----
        fs.create("/tr.txt", b"hello")
        fs.truncate("/tr.txt", 2000)
        d = fs.read_file("/tr.txt")
        check("180 ntfs truncate resident grow sparse",
              len(d) == 2000 and d[:5] == b"hello" and set(d[5:]) == {0}, len(d))
        fs.truncate("/tr.txt", 900)
        check("180 ntfs truncate shrink", fs.read_file("/tr.txt") == b"hello" + b"\0" * 895)
        fs.truncate("/tr.txt", 5000)
        d = fs.read_file("/tr.txt")
        check("180 ntfs truncate grow again",
              len(d) == 5000 and d[:900] == b"hello" + b"\0" * 895 and set(d[900:]) == {0})
        fs.truncate("/tr.txt", 0)
        check("180 ntfs truncate to zero",
              fs.read_file("/tr.txt") == b"" and fs.stat("/tr.txt").size == 0)
        fs.create("/dense.bin", b"ABCD" * 1250)  # 5000 bytes
        fs.truncate("/dense.bin", 9000)
        d = fs.read_file("/dense.bin")
        check("180 ntfs dense grow crosses cluster zeroes slack",
              len(d) == 9000 and d[:5000] == b"ABCD" * 1250 and set(d[5000:]) == {0})
        fs.truncate("/dense.bin", 5000)
        fs.truncate("/dense.bin", 12000)
        d = fs.read_file("/dense.bin")
        check("180 ntfs dense shrink/grow", d == b"ABCD" * 1250 + b"\0" * 7000)
        fs.truncate("/dense.bin", 4097)
        fs.truncate("/dense.bin", 8193)
        d = fs.read_file("/dense.bin")
        check("180 ntfs dense grow within/after cluster",
              d[:4097] == b"ABCD" * 1024 + b"A" and set(d[4097:]) == {0}, len(d))
        fs.create("/small_tr.txt", b"abcdef")
        fs.truncate("/small_tr.txt", 3)
        fs.truncate("/small_tr.txt", 10)
        check("180 ntfs resident truncate zero pad",
              fs.read_file("/small_tr.txt") == b"abc" + b"\0" * 7)

        # ---- alternate data streams ----
        fs.create("/ads.txt", b"base")
        fs.write_stream("/ads.txt", "Zone.Identifier", b"[ZoneTransfer]\r\nZoneId=3\r\n")
        fs.write_stream("/ads.txt", "big", b"B" * 9000)
        sd = dict(fs.streams("/ads.txt"))
        check("180 ntfs ads streams list",
              sd.get("") == 4 and sd.get("Zone.Identifier") == 26 and sd.get("big") == 9000, str(sd))
        check("180 ntfs ads read",
              fs.read_stream("/ads.txt", "Zone.Identifier") == b"[ZoneTransfer]\r\nZoneId=3\r\n"
              and fs.read_stream("/ads.txt", "big") == b"B" * 9000
              and fs.read_stream("/ads.txt", "") == b"base")
        fs.truncate_stream("/ads.txt", "big", 10000)
        check("180 ntfs ads truncate grow",
              fs.read_stream("/ads.txt", "big") == b"B" * 9000 + b"\0" * 1000)
        fs.truncate_stream("/ads.txt", "big", 10)
        check("180 ntfs ads truncate shrink", fs.read_stream("/ads.txt", "big") == b"B" * 10)
        fs.write_stream("/ads.txt", "Zone.Identifier", b"Z" * 800)
        check("180 ntfs ads nonresident write",
              fs.read_stream("/ads.txt", "Zone.Identifier") == b"Z" * 800)
        fs.delete_stream("/ads.txt", "Zone.Identifier")
        check("180 ntfs ads delete", "Zone.Identifier" not in dict(fs.streams("/ads.txt")))
        for name, fn in (
            ("default", lambda: fs.delete_stream("/ads.txt", "")),
            ("bad name", lambda: fs.write_stream("/ads.txt", "a/b", b"x")),
            ("missing path", lambda: fs.write_stream("/no-such", "s", b"x")),
            ("missing stream", lambda: fs.delete_stream("/ads.txt", "nope")),
        ):
            ok = False
            try:
                fn()
            except (RuntimeError, OSError) as e:
                ok = True
            check(f"180 ntfs ads rejects {name}", ok)
        check("180 ntfs ads errors preserve data",
              fs.read_stream("/ads.txt", "") == b"base"
              and fs.read_stream("/ads.txt", "big") == b"B" * 10)

        # ---- extended attributes (resident and non-resident $EA) ----
        fs.create("/xa.txt", b"x")
        fs.setxattr("/xa.txt", "user.alpha", b"one")
        fs.setxattr("/xa.txt", "USER.ALPHA", b"two")
        fs.setxattr("/xa.txt", "user.empty", b"")
        fs.setxattr("/xa.txt", "user.zone", b"Z" * 1000)
        fs.setxattr("/xa.txt", "user.big", b"Q" * 60000)
        check("180 ntfs xattr replace case-insensitive",
              fs.getxattr("/xa.txt", "user.alpha") == b"two"
              and fs.listxattr("/xa.txt") == ["USER.ALPHA", "user.big", "user.empty", "user.zone"],
              str(fs.listxattr("/xa.txt")))
        check("180 ntfs xattr values",
              fs.getxattr("/xa.txt", "user.empty") == b""
              and fs.getxattr("/xa.txt", "user.zone") == b"Z" * 1000
              and fs.getxattr("/xa.txt", "user.big") == b"Q" * 60000)
        for name, val in (("", b"x"), ("bad\x01", b"x"), ("é", b"x"), ("x" * 256, b"x"),
                          ("huge", b"x" * 65536)):
            ok = False
            try:
                fs.setxattr("/xa.txt", name, val)
            except (RuntimeError, OSError):
                ok = True
            check(f"180 ntfs xattr rejects {name[:10]!r}", ok)
        try:
            fs.removexattr("/xa.txt", "missing")
            ok = False
        except (RuntimeError, OSError) as e:
            ok = "not found" in str(e)
        check("180 ntfs xattr missing remove", ok)
        fs.setxattr("/xa.txt", "user.big", b"small")
        fs.removexattr("/xa.txt", "USER.BIG")
        check("180 ntfs xattr shrink back to resident",
              "user.big" not in fs.listxattr("/xa.txt")
              and fs.getxattr("/xa.txt", "user.zone") == b"Z" * 1000)
        fs.write_stream("/xa.txt", "keep", b"kept")
        fs.create("/xa.txt", b"new default")
        check("180 ntfs overwrite keeps xattr and ads",
              fs.getxattr("/xa.txt", "user.zone") == b"Z" * 1000
              and fs.read_stream("/xa.txt", "keep") == b"kept"
              and fs.read_file("/xa.txt") == b"new default")

        # ---- hard links ----
        fs.create("/hl_a.txt", b"shared")
        fs.link("/hl_a.txt", "/hl_b.txt")
        check("180 ntfs link creates second name",
              fs.stat("/hl_a.txt").nlink == 2 and fs.stat("/hl_a.txt").inode == fs.stat("/hl_b.txt").inode
              and fs.read_file("/hl_b.txt") == b"shared")
        fs.create("/hl_b.txt", b"changed")
        check("180 ntfs overwrite through hard link",
              fs.read_file("/hl_a.txt") == b"changed" and fs.read_file("/hl_b.txt") == b"changed"
              and fs.stat("/hl_a.txt").nlink == 2)
        fs.rename("/hl_a.txt", "/HL_A.TXT")
        fs.rename("/HL_A.TXT", "/hl_b.txt")  # distinct links to same inode: no-op
        hl_names = sorted(e.name for e in fs.ls("/") if e.name.lower() in ("hl_a.txt", "hl_b.txt"))
        check("180 ntfs hardlink case rename and no-op rename",
              hl_names == ["HL_A.TXT", "hl_b.txt"]
              and fs.read_file("/HL_A.TXT") == b"changed" and fs.read_file("/hl_b.txt") == b"changed")
        fs.mkdir("/hldir")
        fs.link("/hl_b.txt", "/hldir/c.txt")
        fs.rename("/HL_A.TXT", "/hldir/moved.txt")
        check("180 ntfs hardlink cross-dir move keeps other links",
              fs.exists("/hl_b.txt") and fs.read_file("/hldir/moved.txt") == b"changed"
              and fs.read_file("/hldir/c.txt") == b"changed"
              and fs.stat("/hl_b.txt").nlink == 3)
        fs.remove("/hl_b.txt")
        fs.remove("/hldir/c.txt")
        check("180 ntfs unlink decrements nlink",
              fs.stat("/hldir/moved.txt").nlink == 1
              and fs.read_file("/hldir/moved.txt") == b"changed")
        fs.remove("/hldir/moved.txt")
        check("180 ntfs unlink last link removes file", not fs.exists("/hldir/moved.txt"))
        for label, fn in (
            ("directory", lambda: fs.link("/hldir", "/hldir_link")),
            ("existing dst", lambda: fs.link("/mt.txt", "/mt_dir2")),
            ("missing src", lambda: fs.link("/nope", "/x")),
        ):
            ok = False
            try:
                fn()
            except (RuntimeError, OSError):
                ok = True
            check(f"180 ntfs link rejects {label}", ok)

        # ---- symlinks / reparse points ----
        fs.mkdir("/sdir")
        fs.create("/sdir/file.txt", b"abcdef")
        fs.symlink("/sdir/rel_link", "file.txt")
        fs.symlink("/sdir/up_link", "..\\mt.txt")
        fs.symlink("/abs_link", "/sdir/file.txt")
        st_l = fs.stat("/sdir/rel_link")
        st_f = fs.stat("/sdir/rel_link", follow=True)
        check("180 ntfs symlink stat no-follow/follow",
              st_l.is_symlink and st_l.link_target == "file.txt" and not st_f.is_symlink
              and st_f.size == 6 and st_l.mode == 0o120777)
        check("180 ntfs symlink read/write target",
              fs.read_file("/sdir/rel_link") == b"abcdef"
              and fs.read_file("/sdir/up_link") == b"m"
              and fs.read_file("/abs_link") == b"abcdef"
              and fs.readlink("/sdir/rel_link") == "file.txt")
        fs.mkdir("/dparent")
        fs.create("/dparent/f", b"12345")
        fs.symlink("/dlink", "dparent")
        fs.create("/dlink/new.txt", b"via dir link")
        fs.truncate("/dlink/f", 2)
        fs.set_meta("/dlink/f", None, 1700000500)
        fs.setxattr("/dlink/f", "user.link", b"v")
        fs.write_stream("/dlink/f", "ads", b"through")
        check("180 ntfs ops through symlinked parent",
              fs.read_file("/dparent/new.txt") == b"via dir link"
              and fs.read_file("/dparent/f") == b"12"
              and fs.stat("/dparent/f").mtime == "2023-11-14 22:21:40 UTC"
              and fs.getxattr("/dparent/f", "user.link") == b"v"
              and fs.read_stream("/dparent/f", "ads") == b"through")
        fs.symlink("/flink", "dparent/f")
        fs.write_stream("/flink", "ads2", b"target-ads")
        fs.truncate_stream("/flink", "ads2", 6)
        fs.setxattr("/flink", "user.target", b"t")
        fs.set_meta("/flink", None, 1700000600)
        fs.link("/flink", "/flink_hard")
        check("180 ntfs ops through symlink leaf",
              fs.read_stream("/dparent/f", "ads2") == b"target"
              and fs.getxattr("/dparent/f", "user.target") == b"t"
              and fs.stat("/dparent/f").mtime == "2023-11-14 22:23:20 UTC"
              and fs.stat("/flink_hard").nlink == 2
              and fs.read_file("/flink_hard") == b"12")
        fs.delete_stream("/flink", "ads2")
        fs.write_file("/flink", b"plain")
        check("180 ntfs overwrite converts symlink to file",
              not fs.stat("/flink").is_symlink and fs.read_file("/flink") == b"plain"
              and fs.read_file("/dparent/f") == b"12")
        fs.symlink("/dangling", "missing-target")
        ok = False
        try:
            fs.read_file("/dangling")
        except (RuntimeError, OSError):
            ok = True
        check("180 ntfs dangling symlink read error", ok and fs.stat("/dangling").is_symlink)
        ok = False
        try:
            fs.symlink("/abs_link", "other")
        except (RuntimeError, OSError) as e:
            ok = "exists" in str(e)
        check("180 ntfs symlink existing rejected", ok)

        # ---- compressed stream refusal + rewrite-to-plain ----
        comp_src = os.path.join(IMG, "ntfs_compressed.img")
        comp_ok = False
        if os.path.exists(comp_src):
            cw = os.path.join(td, "comp.img")
            shutil.copyfile(comp_src, cw)
            cfs = q.open(cw, writable=True).filesystem()
            try:
                cfs.truncate("/comp.bin", 100)
            except (RuntimeError, OSError) as e:
                comp_ok = "compressed" in str(e)
            check("180 ntfs compressed truncate rejected", comp_ok)
            check("180 ntfs compressed read intact",
                  cfs.read_file("/comp.bin").startswith(b"hello compressed world."))
            cfs.write_file("/comp.bin", b"now plain")
            check("180 ntfs compressed overwrite converts to plain",
                  cfs.read_file("/comp.bin") == b"now plain")
            cfs = None
            gc.collect()
            rawc = _NtfsRaw(cw)
            cno = rawc.lookup(5, "comp.bin")
            dat = next((a for a in rawc.record(cno)["attrs"] if a["kind"] == 0x80 and a["name"] == ""), None)
            # Raw parser does not expose flags; use record offset lookup via bit test helper below.
            check("180 ntfs compressed fixture reopens",
                  q.open(cw).filesystem().read_file("/comp.bin") == b"now plain")

        # ---- raw index order and directory flags ----
        fs.mkdir("/rsmall")
        for nm in ("straße", "strasse", "😀emoji"):
            fs.create("/rsmall/" + nm, b"s")
        fs.mkdir("/order")
        for nm, val in (("straße", b"1"), ("strasse", b"2"), ("😀emoji", b"3"), ("zeta", b"4")):
            fs.create("/order/" + nm, val)
        fs.link("/order/strasse", "/order/aaa-hard")
        fs.mkdir("/order/subdir")
        fs.mkdir("/raw_ea")
        fs.create("/raw_ea/f", b"r")
        fs.setxattr("/raw_ea/f", "user.huge", b"E" * 60000)
        fs.setxattr("/raw_ea/f", "user.small", b"small")
        fs.create("/raw_ea/ads", b"default")
        fs.write_stream("/raw_ea/ads", "Zone.Identifier", b"zone-bytes")
        fs.write_stream("/raw_ea/ads", "big", b"M" * 5000)
        fs = None
        gc.collect()

        raw = _NtfsRaw(work)
        rsmall_no = raw.lookup(5, "rsmall")
        rsmall_names = [n for n, _fr in raw.names(rsmall_no)]
        rec_small = raw.record(rsmall_no)
        check("180 ntfs raw resident index sorted",
              rsmall_names == raw.sort_names(rsmall_names)
              and rsmall_names == ["strasse", "straße", "😀emoji"]
              and any(a["kind"] == 0x90 for a in rec_small["attrs"])
              and not any(a["kind"] == 0xa0 and a["name"] == "$I30" for a in rec_small["attrs"]),
              str(rsmall_names))
        order_no = raw.lookup(5, "order")
        names = [n for n, _fr in raw.names(order_no)]
        check("180 ntfs raw order index sorted",
              names == raw.sort_names(names) and set(names) ==
              {"straße", "strasse", "😀emoji", "zeta", "aaa-hard", "subdir"}, str(names))
        sub_key = next(k for fr, k in raw.pairs(order_no)
                       if k[66:66 + k[64] * 2].decode("utf-16le") == "subdir")
        sub_flags = struct.unpack_from("<I", sub_key, 56)[0]
        file_key = next(k for fr, k in raw.pairs(order_no)
                        if k[66:66 + k[64] * 2].decode("utf-16le") == "strasse")
        file_flags = struct.unpack_from("<I", file_key, 56)[0]
        check("180 ntfs raw index directory flags",
              (sub_flags & 0x10000000) != 0 and (sub_flags & 0x10) != 0
              and (file_flags & 0x10000000) == 0, f"{sub_flags:#x} {file_flags:#x}")

        raw_ea_no = raw.lookup(5, "raw_ea")
        fs_no = raw.lookup(raw_ea_no, "f")
        rec_ea = raw.record(fs_no)
        ea_info = next((a for a in rec_ea["attrs"] if a["kind"] == 0xd0), None)
        ea_attr = next((a for a in rec_ea["attrs"] if a["kind"] == 0xe0), None)
        ea_entries = dict(_ntfs_raw_ea_entries(raw, fs_no))
        check("180 ntfs raw EA nonresident layout",
              ea_info is not None and ea_info["nonres"] is False and len(ea_info["value"]) == 8
              and ea_attr is not None and ea_attr["nonres"] is True
              and ea_attr["real_size"] > 60000
              and ea_entries.get("user.huge") == b"E" * 60000
              and ea_entries.get("user.small") == b"small", str(ea_attr))
        ads_no = raw.lookup(raw_ea_no, "ads")
        attrs_ads = raw.record(ads_no)["attrs"]
        data_names = sorted(a["name"] for a in attrs_ads if a["kind"] == 0x80)
        check("180 ntfs raw ADS attributes", data_names == ["", "Zone.Identifier", "big"], str(data_names))

        link_no = raw.lookup(5, "abs_link")
        rp = next((a for a in raw.record(link_no)["attrs"] if a["kind"] == 0xc0), None)
        rp_val = rp["value"] if rp else b""
        rp_tag = struct.unpack_from("<I", rp_val, 0)[0] if len(rp_val) >= 20 else 0
        rp_dlen = struct.unpack_from("<H", rp_val, 4)[0] if len(rp_val) >= 20 else 0
        check("180 ntfs raw symlink reparse layout",
              rp is not None and rp_tag == 0xA000000C and rp_dlen == 12 + 2 * 2 * len("/sdir/file.txt")
              and struct.unpack_from("<I", rp_val, 16)[0] == 0, f"{rp_tag:#x} {rp_dlen}")

        # ---- persistence after reopen ----
        fs = q.open(work).filesystem()
        check("180 ntfs reopen state",
              fs.read_file("/raw_ea/f") == b"r"
              and fs.getxattr("/raw_ea/f", "user.huge") == b"E" * 60000
              and fs.read_stream("/raw_ea/ads", "Zone.Identifier") == b"zone-bytes"
              and fs.read_stream("/raw_ea/ads", "big") == b"M" * 5000
              and fs.read_file("/abs_link") == b"abcdef"
              and fs.read_file("/order/strasse") == b"2"
              and fs.stat("/mt_dir2").is_dir)
        fs = None
        gc.collect()
        raw = None

        # ---- independent ntfs-3g tools ----
        nfix = _ntfs_tool("ntfsfix")
        if nfix:
            env = _ntfs_tool_env(nfix)
            pp = subprocess.run([nfix, "-n", work], capture_output=True, text=True, env=env)
            check("180 ntfs ntfsfix clean",
                  pp.returncode == 0 and "processed successfully" in (pp.stdout + pp.stderr).lower(),
                  (pp.stdout + pp.stderr)[-200:])
        else:
            print("  SKIP 180 ntfs ntfsfix (no ntfsfix)")
        nls = _ntfs_tool("ntfsls")
        if nls:
            env = _ntfs_tool_env(nls)
            pp = subprocess.run([nls, work], capture_output=True, text=True, env=env)
            check("180 ntfs ntfsls lists entries",
                  pp.returncode == 0 and "raw_ea" in pp.stdout and "ads.txt" in pp.stdout,
                  (pp.stdout + pp.stderr)[-160:])
        else:
            print("  SKIP 180 ntfs ntfsls (no ntfsls)")
        ncat = _ntfs_tool("ntfscat")
        if ncat:
            env = _ntfs_tool_env(ncat)
            pp = subprocess.run([ncat, "-f", "-a", "0x80", "-n", "Zone.Identifier",
                                 work, "/raw_ea/ads"], capture_output=True, env=env)
            check("180 ntfs ntfscat reads ADS",
                  pp.returncode == 0 and pp.stdout == b"zone-bytes",
                  repr(pp.stdout[:40]) + repr(pp.stderr[-100:]))
        else:
            print("  SKIP 180 ntfs ntfscat (no ntfscat)")
        ninfo = _ntfs_tool("ntfsinfo")
        if ninfo:
            env = _ntfs_tool_env(ninfo)
            pp = subprocess.run([ninfo, "-f", "-F", "/abs_link", "-m", work],
                                capture_output=True, text=True, env=env)
            low = (pp.stdout + pp.stderr).lower()
            check("180 ntfs ntfsinfo symlink",
                  pp.returncode == 0 and "0xa000000c" in low and "symlink" in low,
                  low[-160:])
            pp = subprocess.run([ninfo, "-f", "-F", "/raw_ea/f", "-m", work],
                                capture_output=True, text=True, env=env)
            low = (pp.stdout + pp.stderr).lower()
            check("180 ntfs ntfsinfo EA attributes",
                  pp.returncode == 0 and "ea_information" in low and "attribute $ea" in low,
                  low[-160:])
        else:
            print("  SKIP 180 ntfs ntfsinfo (no ntfsinfo)")

        # ---- CLI ADS/xattr/symlink/truncate round trip ----
        cli_dir = os.path.join(os.path.dirname(HERE), "cli")
        env = os.environ.copy()
        if os.path.isdir(cli_dir):
            env["PYTHONPATH"] = cli_dir + (":" + env["PYTHONPATH"] if env.get("PYTHONPATH") else "")
        cw2 = os.path.join(td, "cli.img")
        shutil.copyfile(src, cw2)
        def cli(*a, binary=False):
            pp = subprocess.run([sys.executable, "-m", "qemu_fs_cli", *a],
                                capture_output=True, env=env)
            if binary:
                return pp.returncode, pp.stdout, pp.stderr
            return pp.returncode, (pp.stdout + pp.stderr).decode("utf-8", "replace")
        rc, out = cli("setstream", f"{cw2}:/hello.txt", "Zone.Identifier", "zone-cli", "--nul")
        check("180 ntfs cli setstream", rc == 0, out[-120:])
        rc, out = cli("streams", f"{cw2}:/hello.txt")
        check("180 ntfs cli streams", rc == 0 and "(default)" in out and "Zone.Identifier" in out, out)
        rc, dat, err = cli("getstream", f"{cw2}:/hello.txt", "Zone.Identifier", binary=True)
        check("180 ntfs cli getstream", rc == 0 and dat == b"zone-cli\x00", repr(dat) + repr(err[-80:]))
        hf = os.path.join(td, "host.bin")
        with open(hf, "wb") as f:
            f.write(b"H" * 4000)
        rc, out = cli("putstream", f"{cw2}:/hello.txt", "host.dat", hf)
        check("180 ntfs cli putstream", rc == 0, out[-120:])
        rc, out = cli("truncstream", f"{cw2}:/hello.txt", "host.dat", "1000")
        check("180 ntfs cli truncstream", rc == 0, out[-120:])
        rc, out = cli("rmstream", f"{cw2}:/hello.txt", "Zone.Identifier")
        check("180 ntfs cli rmstream", rc == 0, out[-120:])
        rc, out = cli("setxattr", f"{cw2}:/hello.txt", "user.cli", "xattr-cli")
        check("180 ntfs cli setxattr", rc == 0, out[-120:])
        rc, out = cli("xattr", f"{cw2}:/hello.txt")
        check("180 ntfs cli xattr", rc == 0 and "user.cli" in out and "xattr-cli" in out, out)
        rc, out = cli("rmxattr", f"{cw2}:/hello.txt", "user.cli")
        check("180 ntfs cli rmxattr", rc == 0, out[-120:])
        rc, out = cli("truncate", f"{cw2}:/hello.txt", "3")
        check("180 ntfs cli truncate", rc == 0, out[-120:])
        rc, out = cli("symlink", f"{cw2}:/cli_link", "hello.txt")
        check("180 ntfs cli symlink", rc == 0, out[-120:])
        rc, out = cli("readlink", f"{cw2}:/cli_link")
        check("180 ntfs cli readlink", rc == 0 and out.strip() == "hello.txt", out)
        cfs = q.open(cw2).filesystem()
        check("180 ntfs cli result persisted",
              cfs.read_file("/hello.txt") == b"Hel"
              and "host.dat" in dict(cfs.streams("/hello.txt"))
              and cfs.read_stream("/hello.txt", "host.dat") == b"H" * 1000
              and "Zone.Identifier" not in dict(cfs.streams("/hello.txt"))
              and "user.cli" not in cfs.listxattr("/hello.txt")
              and cfs.readlink("/cli_link") == "hello.txt")
        cfs = None
        gc.collect()
    finally:
        shutil.rmtree(td, ignore_errors=True)


def t_ext4_sparse():
    """A legal sparse inode may be larger than the volume: stat and range reads
    must agree, with zeros (not a short read) past the last allocated block."""
    print("ext4 sparse beyond volume")
    fs = q.open(os.path.join(IMG, "ext4_sparse.img")).filesystem()
    st = fs.stat("/sparse.bin")
    check("sparse stat size", st.size == 1000000000, str(st.size))
    check("sparse head", fs.read_range("/sparse.bin", 0, 4) == b"HEAD")
    r = fs.read_range("/sparse.bin", 60 << 20, 8 << 20)
    check("sparse range length", len(r) == 8 << 20, str(len(r)))
    check("sparse range zeros", r == b"\0" * (8 << 20))
    tail = fs.read_range("/sparse.bin", 1000000000 - 8, 8)
    check("sparse eof tail", tail == b"\0" * 8)
    check("sparse past eof", fs.read_range("/sparse.bin", 1000000000, 8) == b"")
    check("fast symlink 60", fs.readlink("/longlink") == "a" * 60)


def t_squashfs_bigdir():
    """6000 names (~1.2 MiB of directory stream) must not hit the old 1 MiB cap;
    lzma/lzo images must fail at open, not on first read."""
    print("squashfs big directory")
    fs = q.open(os.path.join(IMG, "sq_bigdir.img")).filesystem()
    ents = fs.ls("/huge")
    check("bigdir count", len(ents) == 6000, str(len(ents)))
    check("bigdir name", ents[0].name.startswith("file_0000_"), ents[0].name)
    raw = bytearray(open(os.path.join(IMG, "sq_xz.img"), "rb").read())
    raw[20:22] = (2).to_bytes(2, "little")
    tmp = os.path.join(IMG, "_sq_lzma.img")
    try:
        with open(tmp, "wb") as f:
            f.write(raw)
        try:
            q.open(tmp).filesystem()
        except (RuntimeError, OSError) as e:
            check("squashfs lzma rejected at open", "lzma" in str(e), str(e))
        else:
            check("squashfs lzma rejected at open", False, "no error")
    finally:
        if os.path.exists(tmp):
            os.remove(tmp)

def t_open_memory():
    """open_memory wraps bytes in a read-only device; corrupt input must raise,
    and the valid path must read exactly what open() reads."""
    print("open memory")
    work = os.path.join(IMG, "_mem.img")
    try:
        q.mkfs(work, "ext4", size=8 << 20, label="MEM")
        fs = q.open(work, writable=True).filesystem()
        fs.write_file("/a.txt", b"memory-backed")
        fs = None
        gc.collect()
        data = open(work, "rb").read()
        img = q.open_memory(data)
        check("open_memory size", img.size == len(data), str(img.size))
        fs = img.filesystem()
        check("open_memory read", fs.read_file("/a.txt") == b"memory-backed")
        fs = None
        check("open_memory empty", q.open_memory(b"").read_all() == b"")
        junk = b"\x00" * 512
        try:
            q.open_memory(junk).filesystem()
        except (RuntimeError, OSError):
            pass
        else:
            check("open_memory junk rejected", False, "no error")
    finally:
        if os.path.exists(work):
            os.remove(work)

def t_qcow2_zero_cluster():
    """A zero cluster must read as zeros, never fall through to the backing file."""
    print("qcow2 zero cluster")
    cluster = 65536
    base = os.path.join(IMG, "_zero_backing.raw")
    path = os.path.join(IMG, "_zero.qcow2")
    try:
        open(base, "wb").write(pattern(cluster * 2, b"BACKINGDATA"))
        name = os.path.basename(base).encode()
        l1_off, rfc_off, l2_off, bname_off = cluster, 2 * cluster, 3 * cluster, 4 * cluster
        head = bytearray(7 * cluster)
        struct.pack_into(">IIQIIQIIQQIIQ", head, 0, 0x514649FB, 3, bname_off, len(name),
                         16, 2 * cluster, 0, 1, l1_off, rfc_off, 1, 0, 0)
        struct.pack_into(">QQQII", head, 72, 0, 0, 0, 4, 104)
        head[bname_off:bname_off + len(name)] = name
        struct.pack_into(">Q", head, l1_off, l2_off | (1 << 63))
        struct.pack_into(">Q", head, rfc_off, 5 * cluster)
        struct.pack_into(">Q", head, 5 * cluster, 6 * cluster)
        struct.pack_into(">Q", head, l2_off + 0, 1)   # ZERO_PLAIN over a backing file
        struct.pack_into(">Q", head, l2_off + 8, 0)   # unallocated -> backing
        open(path, "wb").write(bytes(head))
        img = q.open(path, allow_backing=True)
        check("qcow2 zero cluster reads zero", img.read(0, 64) == bytes(64), repr(img.read(0, 16)))
        expect = pattern(cluster * 2, b"BACKINGDATA")[cluster:cluster + 11]
        check("qcow2 unallocated reads backing", img.read(cluster, 11) == expect, repr(img.read(cluster, 11)))
    finally:
        for f in (base, path):
            if os.path.exists(f):
                os.remove(f)


def _fat12_image(path):
    """Minimal 1.44 MB FAT12 volume with /SUB/IN.TXT written by hand."""
    ss, total, res, nfat, fatsec, rootent = 512, 2880, 1, 2, 9, 224
    rootsec = rootent * 32 // ss
    data_start = res + nfat * fatsec + rootsec
    img = bytearray(total * ss)
    bs = bytearray(ss)
    bs[0:3] = b"\xEB\x3C\x90"
    bs[3:11] = b"MSDOS5.0"
    struct.pack_into("<HBHBHHBHHHII", bs, 11, ss, 1, res, nfat, rootent, total, 0xF0, fatsec, 18, 2, 0, 0)
    bs[38] = 0x29
    struct.pack_into("<I", bs, 39, 0x12345678)
    bs[43:54] = b"NO NAME    "
    bs[54:62] = b"FAT12   "
    bs[510:512] = b"\x55\xAA"
    img[0:ss] = bs

    def setfat(n, v):
        for f in range(nfat):
            off = (res + f * fatsec) * ss
            i = off + n * 3 // 2
            cur = img[i] | (img[i + 1] << 8)
            cur = (cur & 0x000F) | ((v & 0xFFF) << 4) if n & 1 else (cur & 0xF000) | (v & 0xFFF)
            img[i] = cur & 0xFF
            img[i + 1] = (cur >> 8) & 0xFF

    for n, v in ((0, 0xFF0), (1, 0xFFF), (2, 0xFFF), (3, 0xFFF)):
        setfat(n, v)

    def ent(name, attr, clus, size):
        e = bytearray(32)
        base, _, ext = name.upper().partition(".")
        e[0:11] = (base.ljust(8)[:8] + ext.ljust(3)[:3]).ljust(11)[:11].encode()
        e[11] = attr
        struct.pack_into("<H", e, 26, clus)
        struct.pack_into("<I", e, 28, size)
        return bytes(e)

    root = (res + nfat * fatsec) * ss
    img[root:root + 32] = ent("SUB", 0x10, 2, 0)
    c2 = (data_start + 0) * ss
    img[c2:c2 + 32] = b"." + b" " * 10 + b"\x10" + b"\0" * 20
    img[c2 + 32:c2 + 64] = b".." + b" " * 9 + b"\x10" + b"\0" * 20
    img[c2 + 64:c2 + 96] = ent("IN.TXT", 0x20, 3, 12)
    c3 = (data_start + 1) * ss
    img[c3:c3 + 12] = b"hello fat12\n"
    open(path, "wb").write(bytes(img))


def t_fat12_subdir():
    print("fat12 subdirectory")
    path = os.path.join(IMG, "_fat12.img")
    try:
        _fat12_image(path)
        fs = q.open(path).filesystem()
        check("fat12 root lists SUB", [e.name for e in fs.ls("/")] == ["SUB"], str([e.name for e in fs.ls("/")]))
        check("fat12 subdir lists file", [e.name for e in fs.ls("/SUB")] == ["IN.TXT"], str([e.name for e in fs.ls("/SUB")]))
        check("fat12 subdir read", fs.read_file("/SUB/IN.TXT") == b"hello fat12\n")
    finally:
        if os.path.exists(path):
            os.remove(path)


def t_fat_overwrite():
    """Overwrite must keep the old chain readable until the new one is committed."""
    print("fat overwrite")
    base = os.path.join(IMG, "fat32.img")
    if not os.path.exists(base):
        print("  SKIP fat overwrite (no fat32.img)")
        return
    work = os.path.join(IMG, "_fat_over.img")
    shutil.copyfile(base, work)
    try:
        fs = q.open(work, writable=True).filesystem()
        fs.create("/a.bin", pattern(300000, b"AA"))
        fs.create("/a.bin", pattern(1000, b"BB"))
        check("fat overwrite shrink", fs.read_file("/a.bin") == pattern(1000, b"BB"))
        fs.create("/a.bin", pattern(400000, b"CC"))
        check("fat overwrite grow", fs.read_file("/a.bin") == pattern(400000, b"CC"))
        fs.create("/keep.bin", pattern(200000, b"KK"))
        try:
            fs.create("/fill.bin", pattern(63 * 1024 * 1024, b"FF"))
        except Exception:
            pass
        try:
            fs.create("/keep.bin", pattern(20 * 1024 * 1024, b"GG"))
            check("fat full volume rejects grow", False, "no error")
        except Exception as exc:
            check("fat full volume rejects grow", "no space" in str(exc), str(exc)[:60])
        check("fat old file intact on ENOSPC", fs.read_file("/keep.bin") == pattern(200000, b"KK"))
    finally:
        if os.path.exists(work):
            os.remove(work)



def t_ext4_uninit_flags():
    """The uninit-group regression test must actually reach an uninit group."""
    print("ext4 uninit group geometry")
    work = os.path.join(IMG, "_ext4_uninit_geo.img")
    try:
        if not _mkfs_ext4(work, 512 * 1024 * 1024, ["-O", "uninit_bg"]):
            print("  SKIP ext4 uninit geometry (no mkfs.ext4)")
            return
        raw = open(work, "rb").read(1 << 20)
        bs = 1024 << struct.unpack_from("<I", raw, 1024 + 0x18)[0]
        first = struct.unpack_from("<I", raw, 1024 + 0x14)[0]
        bpg = struct.unpack_from("<I", raw, 1024 + 0x20)[0]
        blocks = struct.unpack_from("<I", raw, 1024 + 0x04)[0]
        desc_size = 64 if struct.unpack_from("<I", raw, 1024 + 0x60)[0] & 0x80 else 32
        if desc_size == 64:
            desc_size = max(64, struct.unpack_from("<H", raw, 1024 + 0xfe)[0])
        gd = (first + 1) * bs
        groups = (blocks + bpg - 1) // bpg
        uninit = [g for g in range(1, groups)
                  if struct.unpack_from("<H", raw, gd + g * desc_size + 0x12)[0] & 0x2]
        if not uninit:
            print("  SKIP ext4 uninit geometry (this mkfs initialises every block bitmap)")
            return
        # the regression payload is 132 MiB; it has to reach at least one lazy group
        payload_blocks = (132 * 1024 * 1024) // bs
        reached = [g for g in uninit if g * bpg < payload_blocks]
        check("ext4 payload reaches a BLOCK_UNINIT group", bool(reached),
              f"uninit={uninit[:3]} covered={payload_blocks // bpg} groups")
    finally:
        if os.path.exists(work):
            os.remove(work)


def t_ext4_write_gates():
    """Volumes we cannot write safely must be refused at the write entry point."""
    print("ext4 write gates")
    if not _mkfs_ext4(os.path.join(IMG, "_gate.img"), 8 << 20):
        print("  SKIP ext4 write gates (no mkfs.ext4)")
        return
    base = os.path.join(IMG, "_gate.img")
    cases = [("meta_bg", ["-O", "^resize_inode,meta_bg", "-b", "4096"]),
             ("bigalloc", ["-O", "bigalloc", "-C", "65536", "-b", "4096"])]
    for label, opts in cases:
        work = os.path.join(IMG, f"_gate_{label}.img")
        try:
            if os.path.exists(work):
                os.remove(work)
            with open(work, "wb") as f:
                f.truncate(256 << 20)
            rc, out = _run(["mkfs.ext4", "-q", "-F"] + opts + [work])
            if rc != 0:
                print(f"  SKIP {label} (mkfs refused: {out.strip()[:60]})")
                continue
            fs = q.open(work, writable=True).filesystem()
            check(f"ext4 {label} not writable", not fs.writable())
            try:
                fs.create("/x.txt", b"x")
                check(f"ext4 {label} write refused", False, "write went through")
            except Exception as exc:
                check(f"ext4 {label} write refused", "not supported" in str(exc), str(exc)[:60])
        finally:
            for f in (work,):
                if os.path.exists(f):
                    os.remove(f)
    if os.path.exists(base):
        os.remove(base)


def t_fat_lfn_overwrite():
    """LFN fragments live in reverse order; overwriting must still find the slot."""
    print("fat lfn overwrite")
    base = os.path.join(IMG, "fat32.img")
    if not os.path.exists(base):
        print("  SKIP fat lfn overwrite (no fat32.img)")
        return
    work = os.path.join(IMG, "_fat_lfn.img")
    shutil.copyfile(base, work)
    try:
        fs = q.open(work, writable=True).filesystem()
        name = "/a-very-long-file-name-for-lfn-test.txt"
        fs.create(name, pattern(5000, b"L1"))
        fs.create(name, pattern(9000, b"L2"))
        check("fat lfn overwrite", fs.read_file(name) == pattern(9000, b"L2"))
        fs.create(name, pattern(1000, b"L3"))
        check("fat lfn shrink", fs.read_file(name) == pattern(1000, b"L3"))
    finally:
        if os.path.exists(work):
            os.remove(work)


def t_symlink_dotdot():
    """Relative symlinks with .. must resolve through the component stack."""
    print("symlink dot-dot")
    if not (_which("mkfs.ext4") and _which("debugfs")):
        print("  SKIP symlink dot-dot (no e2fsprogs)")
        return
    work = os.path.join(IMG, "_link_resolve.img")
    payload = os.path.join(IMG, "_link_target.txt")
    try:
        if not _mkfs_ext4(work, 16 * 1024 * 1024):
            print("  SKIP symlink dot-dot (mkfs failed)")
            return
        open(payload, "wb").write(b"target payload\n")
        _run(["debugfs", "-w", "-R", "mkdir /sub", work])
        _run(["debugfs", "-w", "-R", f"write {payload} /f1", work])
        _run(["debugfs", "-w", "-R", "symlink /sub/link ../f1", work])
        fs = q.open(work, writable=True).filesystem()
        check("symlink .. readlink", fs.readlink("/sub/link") == "../f1", fs.readlink("/sub/link"))
        check("symlink .. resolved", fs.read_file("/sub/link") == b"target payload\n")
    finally:
        for f in (work, payload):
            if os.path.exists(f):
                os.remove(f)


def t_ext4_name_limit():
    print("ext4 name limit")
    if not _which("mkfs.ext4"):
        print("  SKIP ext4 name limit (no mkfs.ext4)")
        return
    work = os.path.join(IMG, "_name_limit.img")
    try:
        if not _mkfs_ext4(work, 8 * 1024 * 1024):
            print("  SKIP ext4 name limit (mkfs failed)")
            return
        fs = q.open(work, writable=True).filesystem()
        try:
            fs.create("/" + "n" * 300, b"x")
            check("ext4 rejects 300-byte name", False, "write went through")
        except Exception as exc:
            check("ext4 rejects 300-byte name", "255" in str(exc), str(exc)[:60])
        check("ext4 accepts 255-byte name", (fs.create("/" + "m" * 255, b"ok") or True))
    finally:
        if os.path.exists(work):
            os.remove(work)


def t_default_read_only():
    """Opening without writable=True must never modify or accept writes."""
    print("default read-only")
    src = os.path.join(IMG, "ext4.img")
    if not os.path.exists(src):
        print("  SKIP default read-only (no ext4.img)")
        return
    work = os.path.join(IMG, "_ro_default.img")
    shutil.copyfile(src, work)
    try:
        before = hashlib.sha256(open(work, "rb").read()).hexdigest()
        fs = q.open(work).filesystem()
        check("default open is read-only", not fs.writable())
        try:
            fs.create("/ro.txt", b"x")
            check("default open rejects create", False, "write went through")
        except Exception as exc:
            check("default open rejects create", "read-only" in str(exc), str(exc)[:60])
        check("default open leaves bytes alone", before == hashlib.sha256(open(work, "rb").read()).hexdigest())
        fs = q.open(work, writable=True).filesystem()
        check("writable open accepts create", fs.writable())
        fs.create("/rw.txt", b"ok")
        check("writable open wrote", q.open(work).filesystem().read_file("/rw.txt") == b"ok")
        try:
            q.open(os.path.join(IMG, "does-not-exist.img"), writable=True)
            check("writable open of missing file raises", False, "no error")
        except Exception:
            check("writable open of missing file raises", True)
    finally:
        if os.path.exists(work):
            os.remove(work)


def t_fat_lfn_long():
    """A 200-character name needs several LFN clusters on a 512 B-cluster volume."""
    print("fat long lfn")
    base = os.path.join(IMG, "fat32.img")
    if not os.path.exists(base):
        print("  SKIP fat long lfn (no fat32.img)")
        return
    work = os.path.join(IMG, "_fat_lfn_long.img")
    shutil.copyfile(base, work)
    try:
        fs = q.open(work, writable=True).filesystem()
        name = "/" + "a" * 196 + ".txt"
        fs.create(name, pattern(7000, b"LL"))
        check("fat 200-char name write", fs.read_file(name) == pattern(7000, b"LL"))
        check("fat 200-char name listed", any(e.name == name[1:] for e in fs.ls("/")))
        fs.mkdir("/" + "d" * 200)
        check("fat 200-char dir", fs.exists("/" + "d" * 200))
        try:
            fs.create("/" + "x" * 300, b"x")
            check("fat rejects 300-char name", False, "write went through")
        except Exception as exc:
            check("fat rejects 300-char name", "255" in str(exc), str(exc)[:60])
    finally:
        if os.path.exists(work):
            os.remove(work)


def t_ext4_journal_csum_gate():
    """Unknown checksum types are refused instead of being treated as crc32c."""
    print("ext4 journal checksum type")
    if not _which("mkfs.ext4"):
        print("  SKIP journal csum type (no mkfs.ext4)")
        return
    work = os.path.join(IMG, "_ext4_jcsum_type.img")
    try:
        if not _mkfs_ext4(work, 16 << 20, ["-b", "1024", "-O", "^metadata_csum,^uninit_bg,^64bit"]):
            print("  SKIP journal csum type (mkfs failed)")
            return
        jsb = _ext4_block_numbers(work, "<8>")[0]
        img = bytearray(open(work, "rb").read())
        struct.pack_into("<H", img, 1024 + 0x3A, 0)
        struct.pack_into("<I", img, 1024 + 0x60, struct.unpack_from("<I", img, 1024 + 0x60)[0] | 4)
        img[jsb * 1024 + 0x50] = 3
        open(work, "wb").write(img)
        try:
            q.open(work, writable=True).filesystem(replay=True)
            check("ext4 unknown journal csum refused", False, "replay went through")
        except Exception as exc:
            check("ext4 unknown journal csum refused",
                  "unsupported journal checksum type" in str(exc), str(exc)[:80])
        struct.pack_into(">I", img, jsb * 1024 + 0x1c, 0)   # start = 0
        open(work, "wb").write(img)
        before = hashlib.sha256(open(work, "rb").read()).hexdigest()
        try:
            q.open(work, writable=True).filesystem(replay=True, force=True)
            check("ext4 unknown journal csum refused with force", False, "replay went through")
        except Exception as exc:
            check("ext4 unknown journal csum refused with force",
                  "unsupported journal checksum type" in str(exc), str(exc)[:80])
        check("ext4 unknown journal csum force leaves image",
              hashlib.sha256(open(work, "rb").read()).hexdigest() == before)

        # type 0 with the csum_v3 feature still set must not skip verification
        _csum_journal_image(work)
        img = bytearray(open(work, "rb").read())
        jsb = _ext4_block_numbers(work, "<8>")[0]
        img[jsb * 1024 + 0x50] = 0
        img[(jsb + 1) * 1024 + 1020] ^= 0xFF
        open(work, "wb").write(img)
        before = hashlib.sha256(open(work, "rb").read()).hexdigest()
        try:
            q.open(work, writable=True).filesystem(replay=True)
            check("ext4 type 0 with csum feature refused", False, "replay went through")
        except Exception as exc:
            check("ext4 type 0 with csum feature refused",
                  "type 0 but csum feature set" in str(exc), str(exc)[:80])
        check("ext4 type 0 refusal leaves image",
              hashlib.sha256(open(work, "rb").read()).hexdigest() == before)

        # type 1 without any csum feature is just as inconsistent
        _csum_journal_image(work)
        img = bytearray(open(work, "rb").read())
        jsb = _ext4_block_numbers(work, "<8>")[0]
        struct.pack_into(">I", img, jsb * 1024 + 0x28, 0)
        open(work, "wb").write(img)
        try:
            q.open(work, writable=True).filesystem(replay=True)
            check("ext4 type 1 without csum feature refused", False, "replay went through")
        except Exception as exc:
            check("ext4 type 1 without csum feature refused",
                  "type 1 but no csum feature" in str(exc), str(exc)[:80])

        # s_maxlen says 1024 blocks but i_size only covers 2: every path must
        # return an error instead of slicing the journal inode out of bounds
        _csum_journal_image(work)
        img = bytearray(open(work, "rb").read())
        jblocks = _ext4_block_numbers(work, "<8>")
        struct.pack_into(">I", img, jblocks[1] * 1024 + 16, 0x02)  # drop LAST_TAG
        open(work, "wb").write(img)
        _run(["debugfs", "-w", "-R", "set_inode_field <8> size 2048", work])
        for force in (False, True):
            label = "force" if force else "default"
            try:
                q.open(work, writable=True).filesystem(replay=True, force=force)
                check(f"ext4 short journal inode {label} errors", False, "replay went through")
            except BaseException as exc:
                text = str(exc)
                check(f"ext4 short journal inode {label} errors",
                      "PanicException" not in type(exc).__name__
                      and ("outside journal inode" in text or "exceeds the journal inode" in text),
                      f"{type(exc).__name__}: {text[:70]}")
    finally:
        if os.path.exists(work):
            os.remove(work)



def _crc32c(data, crc=0xFFFFFFFF):
    """Castagnoli crc32c, bitwise, same convention as src/fs/ext_write.rs."""
    poly = 0x82F63B78
    for b in data:
        crc ^= b
        for _ in range(8):
            crc = (crc >> 1) ^ (poly if crc & 1 else 0)
    return crc & 0xFFFFFFFF


def _csum_journal_image(work, v2=False):
    """Build an ext4 image whose journal holds one csum_v3 transaction for /world.txt.

    Layout: jsb in block 0, descriptor (one tag, SAME_UUID|LAST_TAG) in block 1,
    data in block 2, commit in block 3.  /world.txt starts as 15 X's so a
    successful replay must change it to VALID-CSUM-REPL.
    """
    if not (_which("mkfs.ext4") and _which("debugfs")):
        return None
    if os.path.exists(work):
        os.remove(work)
    if not _mkfs_ext4(work, 16 << 20, ["-b", "1024", "-O", "metadata_csum,^64bit,^uninit_bg"]):
        return None
    with tempfile.TemporaryDirectory(prefix="qfs_jc_") as tmpdir:
        src_hello = os.path.join(tmpdir, "hello.txt")
        src_world = os.path.join(tmpdir, "world.txt")
        with open(src_hello, "w") as fh:
            fh.write("hello original\n")
        with open(src_world, "w") as fh:
            fh.write("X" * 15 + "\n")
        _run(["debugfs", "-w", "-R", f"write {src_hello} /hello.txt", work])
        _run(["debugfs", "-w", "-R", f"write {src_world} /world.txt", work])
    world_blk = _ext4_block_numbers(work, "/world.txt")[0]
    jblocks = _ext4_block_numbers(work, "<8>")
    jstart = jblocks[0]
    jlen = len(jblocks)
    bs = 1024
    big = 0xC03B3998
    img = bytearray(open(work, "rb").read())
    uuid = bytes(img[1024 + 0x68:1024 + 0x78])

    def put(i, data):
        # the journal inode need not be contiguous; map through its block list
        off = jblocks[i] * bs
        img[off:off + bs] = data

    jsb = bytearray(bs)
    struct.pack_into(">III", jsb, 0, big, 4, 0)
    struct.pack_into(">IIIII", jsb, 0x0C, bs, jlen, 1, 1, 1)  # bs, maxlen, first, seq, start
    jsb[0x30:0x40] = uuid
    struct.pack_into(">I", jsb, 0x28, 0x8 | 0x2 if v2 else 0x10)  # csum_v2+64bit / csum_v3
    jsb[0x50] = 1                                                 # crc32c
    struct.pack_into(">I", jsb, 0xfc, _crc32c(bytes(jsb)))
    put(0, jsb)

    seed = _crc32c(uuid)
    data = bytearray(bs)
    data[:16] = b"VALID-CSUM-REPL\n"

    desc = bytearray(bs)
    struct.pack_into(">III", desc, 0, big, 1, 1)
    # jbd2_block_tag_csum_verify(): seed, then seq, then the whole data block
    tag_csum = _crc32c(struct.pack(">I", 1), seed)
    tag_csum = _crc32c(bytes(data), tag_csum)
    if v2:
        # tag_s + 64bit is 14 bytes: 12-byte struct plus a 2-byte increment.
        # Two tags prove the second one starts at +14, not +12.
        hello_blk = _ext4_block_numbers(work, "/hello.txt")[0]
        hello_data = bytearray(bs)
        hello_data[:15] = b"hello original\n"
        tag2_csum = _crc32c(struct.pack(">I", 1), seed)
        tag2_csum = _crc32c(bytes(hello_data), tag2_csum)
        struct.pack_into(">IHHI", desc, 12, world_blk, tag_csum & 0xFFFF, 0x02, 0)
        struct.pack_into(">IHHI", desc, 26, hello_blk, tag2_csum & 0xFFFF, 0x0A, 0)
        struct.pack_into(">I", desc, bs - 4, _crc32c(bytes(desc), seed))
        put(3, hello_data)
    else:
        struct.pack_into(">IIII", desc, 12, world_blk, 0x0A, 0, tag_csum)
        struct.pack_into(">I", desc, bs - 4, _crc32c(bytes(desc), seed))
    put(1, desc)
    put(2, data)

    commit = bytearray(bs)
    struct.pack_into(">III", commit, 0, big, 2, 1)
    struct.pack_into(">I", commit, 16, _crc32c(bytes(commit[0:16] + b"\0" * 4 + commit[20:]), seed))
    put(4 if v2 else 3, commit)

    struct.pack_into("<H", img, 1024 + 0x3A, 0)
    struct.pack_into("<I", img, 1024 + 0x60, struct.unpack_from("<I", img, 1024 + 0x60)[0] | 4)
    open(work, "wb").write(img)
    return world_blk

def t_ext4_journal_valid_csum():
    """A csum_v3 log for /world.txt must replay, change the file and keep /hello.txt."""
    print("ext4 journal valid csum")
    work = os.path.join(IMG, "_ext4_jcsum_ok.img")
    try:
        if not _csum_journal_image(work):
            print("  SKIP journal valid csum (no e2fsprogs)")
            return
        fs = q.open(work, writable=True).filesystem(replay=True)
        check("ext4 csum journal replays", fs.writable())
        check("ext4 csum journal data landed", fs.read_text("/world.txt").strip() == "VALID-CSUM-REPL")
        check("ext4 csum journal untouched file intact", fs.read_text("/hello.txt").strip() == "hello original")

        _csum_journal_image(work)
        img = bytearray(open(work, "rb").read())
        jstart = _ext4_block_numbers(work, "<8>")[0]
        img[(jstart + 1) * 1024 + 24] ^= 0xFF   # tagcsum of the single tag
        open(work, "wb").write(img)
        try:
            q.open(work, writable=True).filesystem(replay=True)
            check("ext4 csum journal refuses corruption", False, "replay went through")
        except Exception as exc:
            check("ext4 csum journal refuses corruption", "checksum mismatch" in str(exc), str(exc)[:80])
        fs = q.open(work, writable=True).filesystem(replay=True, force=True)
        check("ext4 csum journal force replays", fs.read_text("/world.txt").strip() == "VALID-CSUM-REPL")

        # corrupt the data block only; the descriptor block checksum stays valid,
        # so rejection can only come from the per-tag data checksum
        _csum_journal_image(work)
        img = bytearray(open(work, "rb").read())
        jstart = _ext4_block_numbers(work, "<8>")[0]
        img[(jstart + 2) * 1024 + 100] ^= 0xFF
        open(work, "wb").write(img)
        before = hashlib.sha256(open(work, "rb").read()).hexdigest()
        try:
            q.open(work, writable=True).filesystem(replay=True)
            check("ext4 csum journal refuses corrupt data block", False, "replay went through")
        except Exception as exc:
            check("ext4 csum journal refuses corrupt data block",
                  "data block" in str(exc) and "checksum mismatch" in str(exc), str(exc)[:90])
        check("ext4 corrupt data block refusal leaves image",
              hashlib.sha256(open(work, "rb").read()).hexdigest() == before)

        # csum_v2 stores only the low 16 bits of the same tag checksum
        _csum_journal_image(work, v2=True)
        fs = q.open(work, writable=True).filesystem(replay=True)
        check("ext4 csum_v2 journal replays", fs.read_text("/world.txt").strip() == "VALID-CSUM-REPL")
    finally:
        if os.path.exists(work):
            os.remove(work)


def _erofs_crc32c(crc, data):
    for byte in data:
        crc ^= byte
        for _ in range(8):
            crc = (crc >> 1) ^ 0x82F63B78 if crc & 1 else crc >> 1
    return crc


def _erofs_u16(b, off):
    return struct.unpack_from("<H", b, off)[0]


def _erofs_u32(b, off):
    return struct.unpack_from("<I", b, off)[0]


def _erofs_u64(b, off):
    return struct.unpack_from("<Q", b, off)[0]


def _erofs_reseal(b):
    """Recompute the superblock crc32c after mutating an image."""
    bs = 1 << b[1024 + 0x0C]
    if _erofs_u32(b, 1024 + 0x08) & 1:
        b[1024 + 0x04:1024 + 0x08] = b"\0\0\0\0"
        got = _erofs_crc32c(0xFFFFFFFF, bytes(b[1024:bs]))
        struct.pack_into("<I", b, 1024 + 0x04, got)


def _erofs_inode(blob, nid):
    bs = 1 << blob[1024 + 0x0C]
    off = _erofs_u32(blob, 1024 + 0x28) * bs + nid * 32
    fmt = _erofs_u16(blob, off)
    version = fmt & 1
    layout = (fmt >> 1) & 7
    isize = 32 if version == 0 else 64
    size = _erofs_u32(blob, off + 8) if version == 0 else _erofs_u64(blob, off + 8)
    xic = _erofs_u16(blob, off + 2)
    xattr = 0 if xic == 0 else 12 + 4 * (xic - 1)
    return off, version, layout, isize, size, xattr, _erofs_u32(blob, off + 0x10)


def _erofs_dir_data(blob, nid):
    off, _ver, layout, isize, size, xattr, raw = _erofs_inode(blob, nid)
    bs = 1 << blob[1024 + 0x0C]
    if layout == 0:          # flat plain
        return bytes(blob[raw * bs:raw * bs + size])
    if layout == 2:          # flat inline
        start = off + isize + xattr
        return bytes(blob[start:start + size])
    raise RuntimeError("test helper: unsupported erofs dir layout %d" % layout)


def _erofs_find(blob, path):
    """Resolve a path in a fixture to its full 64-bit nid (test-side parser)."""
    nid = _erofs_u16(blob, 1024 + 0x0E)
    for part in path.strip("/").split("/"):
        data = _erofs_dir_data(blob, nid)
        bs = 1 << blob[1024 + 0x0C]
        found = None
        for base in range(0, len(data), bs):
            blk = data[base:base + bs]
            nameoff = _erofs_u16(blk, 8)
            count = nameoff // 12
            for i in range(count):
                noff = _erofs_u16(blk, i * 12 + 8)
                nend = _erofs_u16(blk, (i + 1) * 12 + 8) if i + 1 < count else len(blk)
                name = blk[noff:nend].split(b"\0")[0].decode("utf-8", "replace")
                if name == part:
                    found = _erofs_u64(blk, i * 12)
                    break
            if found is not None:
                break
        if found is None:
            raise RuntimeError("test helper: %s not found in fixture" % path)
        nid = found
    return nid


def _erofs_big_bytes():
    return bytes((i * 7) % 251 for i in range(9000))


def t_erofs():
    """Read a real mkfs.erofs image: dirs, inline data, cross-block file, symlink."""
    print("erofs")
    img = os.path.join(IMG, "erofs.img")
    if not os.path.exists(img):
        print("  SKIP erofs (no erofs.img)")
        return
    fs = q.open(img).filesystem()
    check("erofs detected", fs.kind_name == "erofs", fs.kind_name)
    names = sorted(e.name for e in fs.list("/"))
    check("erofs root listing", names == ["big.bin", "dir", "empty", "hello.txt", "link", "many"], str(names))
    check("erofs inline file", fs.read_file("/hello.txt") == b"hello erofs\n")
    check("erofs cross-block file", fs.read_file("/big.bin") == _erofs_big_bytes())
    check("erofs nested file", fs.read_file("/dir/nested.txt") == b"n" * 5000)
    check("erofs empty file", fs.read_file("/empty") == b"")
    st = fs.stat("/empty")
    check("erofs stat empty", st.size == 0 and not st.is_dir)
    check("erofs stat dir", fs.stat("/dir").is_dir)
    check("erofs compact mtime inherits build_time",
          fs.stat("/hello.txt").mtime == "2023-11-14 22:13:20 UTC", fs.stat("/hello.txt").mtime)
    check("erofs readlink", fs.readlink("/link") == "hello.txt")
    many = fs.list("/many")
    check("erofs multi-block dir", len(many) == 400 and sorted(e.name for e in many)[0] == "f000", len(many))
    check("erofs read-only", fs.writable() is False)
    ecaps = fs.capabilities()
    check("erofs capability write", ecaps.get("write") is True and
          ecaps.get("create") is True and ecaps.get("open_writable") is False, str(ecaps))
    try:
        fs.create("/nope", b"x")
        check("erofs create refused", False, "create succeeded")
    except Exception as exc:
        check("erofs create refused", "read-only" in str(exc), str(exc)[:80])

    td = tempfile.mkdtemp(prefix="qfs_erofs_")
    try:
        fs.extract(td, allow_symlinks=True)
        with open(os.path.join(td, "big.bin"), "rb") as f:
            check("erofs extract big.bin", f.read() == _erofs_big_bytes())
        link = os.path.join(td, "link")
        check("erofs extract symlink", os.path.islink(link) and os.readlink(link) == "hello.txt")
    finally:
        shutil.rmtree(td, ignore_errors=True)


def t_erofs_write():
    """EROFS write path: full file operations with whole-image rebuild."""
    print("erofs write")
    td = tempfile.mkdtemp(prefix="qfs_erofs_w_")
    try:
        path = os.path.join(td, "erofs.img")
        q.mkfs(path, "erofs", size=4 << 20, label="ROFS")
        fs = q.open(path, writable=True).filesystem()
        check("erofs write kind", fs.kind_name == "erofs", fs.kind_name)
        check("erofs write writable", fs.writable() is True)
        caps = fs.capabilities()
        check("erofs write caps", all(caps.get(op) for op in
              ("write", "create", "mkdir", "remove", "symlink", "chmod", "mtime", "rename", "truncate"))
              and not caps.get("xattr") and not caps.get("link"), str(caps))
        fs.mkdir("/dir")
        fs.mkdir("/dir/sub")
        fs.write_file("/hello.txt", b"hello erofs writer\n")
        big = pattern(9000, b"EROFW")
        fs.write_file("/dir/big.bin", big)
        fs.write_file("/empty", b"")
        fs.write_file("/中文.txt", "你好 EROFS\n".encode("utf-8"))
        fs.symlink("/link", "hello.txt")
        fs.set_meta("/hello.txt", 0o640, 1700000000)
        check("erofs write mode/mtime",
              fs.stat("/hello.txt").mode & 0o7777 == 0o640 and
              fs.stat("/hello.txt").mtime_unix == 1700000000,
              (oct(fs.stat("/hello.txt").mode), fs.stat("/hello.txt").mtime_unix))
        fs.truncate("/dir/big.bin", 5000)
        expected_big = big[:5000]
        fs.write_file("/trunc.txt", b"abcdef")
        fs.truncate("/trunc.txt", 10)
        check("erofs truncate grow", fs.read_file("/trunc.txt") == b"abcdef\0\0\0\0")
        fs.rename("/dir/big.bin", "/dir/renamed.bin")
        fs.rename("/dir/sub", "/moved")
        fs.write_file("/dir/over.txt", b"one")
        fs.write_file("/over_target.txt", b"two")
        fs.rename("/over_target.txt", "/dir/over.txt")
        check("erofs rename overwrite", fs.read_file("/dir/over.txt") == b"two")
        fs.remove("/empty")
        with fs.open("/stream.bin", "wb") as fh:
            fh.write(b"A" * 1000)
            fh.write(b"B" * 3000)
        wf = fs.open("/abort.bin", "wb")
        wf.write(b"Z" * 1000)
        del wf
        check("erofs abort leaves empty",
              fs.exists("/abort.bin") and fs.stat("/abort.bin").size == 0)
        fs.chmod("/hello.txt", 0o600)
        check("erofs chmod", fs.stat("/hello.txt").mode & 0o7777 == 0o600)
        del fs
        fs = q.open(path).filesystem()
        check("erofs write reopen kind", fs.kind_name == "erofs", fs.kind_name)
        check("erofs write reopen content", fs.read_file("/hello.txt") == b"hello erofs writer\n")
        check("erofs write reopen big", fs.read_file("/dir/renamed.bin") == expected_big)
        check("erofs write unicode", fs.read_file("/中文.txt") == "你好 EROFS\n".encode("utf-8"))
        check("erofs write link", fs.readlink("/link") == "hello.txt")
        check("erofs write moved dir", fs.stat("/moved").is_dir)
        check("erofs write stream", fs.read_file("/stream.bin") == b"A" * 1000 + b"B" * 3000)
        check("erofs write overwrite", fs.read_file("/dir/over.txt") == b"two")
        check("erofs write removed", not fs.exists("/empty"))
        check("erofs write mtime preserved", fs.stat("/hello.txt").mtime_unix == 1700000000,
              fs.stat("/hello.txt").mtime_unix)
        check("erofs write read-only handle", fs.writable() is False and fs.capabilities().get("write") is True)
        try:
            fs.write_file("/nope", b"x")
            check("erofs write ro refused", False, "write succeeded")
        except Exception as exc:
            check("erofs write ro refused", "read-only" in str(exc), str(exc)[:80])
    finally:
        shutil.rmtree(td, ignore_errors=True)


def t_iso9660():
    """ISO 9660 read/write: mkfs, full file operations, Rock Ridge + Joliet."""
    print("iso9660 write")
    td = tempfile.mkdtemp(prefix="qfs_iso_w_")
    try:
        path = os.path.join(td, "test.iso")
        q.mkfs(path, "iso", size=2 << 20, label="QFSISO")
        raw = open(path, "rb").read()
        check("iso mkfs pvd", raw[16 * 2048] == 1 and raw[16 * 2048 + 1:16 * 2048 + 6] == b"CD001")
        check("iso mkfs joliet svd", raw[17 * 2048] == 2 and raw[17 * 2048 + 1:17 * 2048 + 6] == b"CD001"
              and raw[17 * 2048 + 88:17 * 2048 + 91] == b"%/E")
        check("iso mkfs terminator", raw[18 * 2048] == 255)
        fs = q.open(path, writable=True).filesystem()
        check("iso kind", fs.kind_name == "iso9660", fs.kind_name)
        check("iso writable", fs.writable() is True)
        caps = fs.capabilities()
        check("iso caps", all(caps.get(op) for op in
              ("write", "create", "mkdir", "remove", "symlink", "chmod", "mtime", "rename", "truncate"))
              and not caps.get("xattr") and not caps.get("link"), str(caps))
        check("iso empty root", fs.ls("/") == [])
        fs.mkdir("/dir")
        fs.mkdir("/dir/sub")
        fs.mkdir("/many")
        for i in range(55):
            fs.write_file("/many/file_%02d_with_a_long_name.txt" % i, (b"line %02d\n" % i) * (i + 1))
        big = pattern(100000, b"ISOBIG")
        fs.write_file("/dir/sub/big.bin", big)
        fs.write_file("/hello.txt", b"hello iso writer\n")
        fs.write_file("/empty", b"")
        fs.write_file("/中文 名字.txt", "你好 ISO9660\n".encode("utf-8"))
        fs.symlink("/link", "hello.txt")
        fs.symlink("/dir/abs-link", "/dir/sub/big.bin")
        fs.set_meta("/hello.txt", 0o640, 1700000000)
        check("iso mode/mtime",
              fs.stat("/hello.txt").mode & 0o7777 == 0o640 and
              fs.stat("/hello.txt").mtime_unix == 1700000000,
              (oct(fs.stat("/hello.txt").mode), fs.stat("/hello.txt").mtime_unix))
        fs.write_file("/trunc.txt", b"abcdef")
        fs.truncate("/trunc.txt", 10)
        check("iso truncate grow", fs.read_file("/trunc.txt") == b"abcdef\0\0\0\0")
        fs.write_file("/del.txt", b"gone")
        fs.remove("/del.txt")
        fs.rename("/many/file_00_with_a_long_name.txt", "/many/renamed.txt")
        fs.write_file("/a.txt", b"one")
        fs.write_file("/b.txt", b"two")
        fs.rename("/a.txt", "/b.txt")
        check("iso rename overwrite", fs.read_file("/b.txt") == b"one")
        with fs.open("/stream.bin", "wb") as fh:
            fh.write(b"C" * 1500)
            fh.write(b"D" * 2500)
        wf = fs.open("/abort.bin", "wb")
        wf.write(b"Z" * 500)
        del wf
        check("iso abort leaves empty",
              fs.exists("/abort.bin") and fs.stat("/abort.bin").size == 0)
        fs.chmod("/hello.txt", 0o600)
        del fs
        fs = q.open(path).filesystem()
        check("iso reopen kind", fs.kind_name == "iso9660", fs.kind_name)
        check("iso reopen rr", fs.info().get("rock_ridge") == "true", str(fs.info()))
        check("iso reopen hello", fs.read_file("/hello.txt") == b"hello iso writer\n")
        check("iso reopen unicode", fs.read_file("/中文 名字.txt") == "你好 ISO9660\n".encode("utf-8"))
        check("iso reopen big", fs.read_file("/dir/sub/big.bin") == big)
        check("iso reopen many", len(fs.ls("/many")) == 55 and
              any(e.name == "renamed.txt" for e in fs.ls("/many")))
        check("iso reopen link", fs.readlink("/link") == "hello.txt" and
              fs.readlink("/dir/abs-link") == "/dir/sub/big.bin")
        check("iso reopen empty", fs.read_file("/empty") == b"")
        check("iso reopen stream", fs.read_file("/stream.bin") == b"C" * 1500 + b"D" * 2500)
        check("iso reopen mtime", fs.stat("/hello.txt").mtime_unix == 1700000000,
              fs.stat("/hello.txt").mtime_unix)
        check("iso reopened mode", fs.stat("/hello.txt").mode & 0o7777 == 0o600)
        check("iso ro capabilities", fs.writable() is False and fs.capabilities().get("write") is True)
        try:
            fs.write_file("/nope", b"x")
            check("iso ro refused", False, "write succeeded")
        except Exception as exc:
            check("iso ro refused", "read-only" in str(exc), str(exc)[:80])
        del fs

        # Independent validation with pycdlib when available (not required).
        try:
            import pycdlib
        except Exception:
            pycdlib = None
        if pycdlib is not None:
            iso = pycdlib.PyCdlib()
            iso.open(path)
            check("iso pycdlib rr", bool(iso.rock_ridge))
            check("iso pycdlib joliet", iso.joliet_vd is not None)
            rr_entries = {}
            for root, dirs, files in iso.walk(rr_path="/"):
                for name in list(dirs) + list(files):
                    p = (root.rstrip("/") + "/" + name) if root != "/" else "/" + name
                    rr_entries[p] = True
            check("iso pycdlib tree", "/hello.txt" in rr_entries and "/中文 名字.txt" in rr_entries
                  and "/dir/abs-link" in rr_entries)
            out = os.path.join(td, "pycd_big.bin")
            iso.get_file_from_iso(out, rr_path="/dir/sub/big.bin")
            check("iso pycdlib big content", open(out, "rb").read() == big)
            out = os.path.join(td, "pycd_joliet.txt")
            iso.get_file_from_iso(out, joliet_path="/中文 名字.txt;1")
            check("iso pycdlib joliet unicode",
                  open(out, "rb").read() == "你好 ISO9660\n".encode("utf-8"))
            iso.close()

            # Read and rewrite a pycdlib-generated Rock Ridge + Joliet ISO.
            ext = os.path.join(td, "external.iso")
            iso = pycdlib.PyCdlib()
            iso.new(joliet=3, rock_ridge="1.09", vol_ident="EXT")
            iso.add_directory(iso_path="/DIR", rr_name="dir", joliet_path="/dir")
            iso.add_fp(__import__("io").BytesIO(b"external data"), 13, iso_path="/DIR/F.TXT;1",
                       rr_name="f.txt", joliet_path="/dir/f.txt")
            iso.add_symlink(symlink_path="/LINK", rr_symlink_name="link", rr_path="/DIR/F.TXT;1",
                            joliet_path="/link")
            iso.write(ext)
            iso.close()
            fs = q.open(ext, writable=True).filesystem()
            check("iso external read", fs.read_file("/dir/f.txt") == b"external data" and
                  fs.readlink("/link") == "/DIR/F.TXT;1")
            fs.write_file("/added.txt", b"added")
            del fs
            fs = q.open(ext).filesystem()
            check("iso external rewritten", fs.read_file("/added.txt") == b"added")
            del fs
            iso = pycdlib.PyCdlib(); iso.open(ext); iso.close()

        # A filesystem written inside a qcow2 container.
        qcow_src = os.path.join(IMG, "disk.qcow2")
        if os.path.exists(qcow_src):
            qcow = os.path.join(td, "iso_in.qcow2")
            shutil.copyfile(qcow_src, qcow)
            img = q.open(qcow, writable=True)
            fs = img.format_fs("iso", label="QCOWISO", force=True)
            fs.write_file("/in_qcow.txt", b"inside qcow2")
            del fs; del img
            fs = q.open(qcow).filesystem()
            check("iso in qcow2", fs.kind_name == "iso9660" and
                  fs.read_file("/in_qcow.txt") == b"inside qcow2")
    finally:
        shutil.rmtree(td, ignore_errors=True)



def t_erofs_iso_regressions():
    """Regression checks from the independent review of v1.11.0."""
    print("erofs/iso regressions")
    td = tempfile.mkdtemp(prefix="qfs_ei_reg_")
    try:
        # EROFS: only 4096-byte blocks are writable.
        ep = os.path.join(td, "blocksize.img")
        try:
            q.mkfs(ep, "erofs", size=1 << 20, block_size=2048)
            check("erofs non-4096 mkfs rejected", False, "mkfs succeeded")
        except Exception as exc:
            check("erofs non-4096 mkfs rejected", "4096" in str(exc), str(exc)[:120])

        # EROFS: unused tail is scrubbed, live info blocks stay device-sized,
        # rename(path, path) is a no-op on directories.
        ep = os.path.join(td, "tail.img")
        q.mkfs(ep, "erofs", size=16 << 20, label="ROFS")
        fs = q.open(ep, writable=True).filesystem()
        check("erofs initial blocks", int(fs.info()["blocks"]) == 4096, fs.info().get("blocks"))
        fs.mkdir("/d")
        fs.write_file("/d/f", b"x")
        try:
            fs.rename("/d", "/d")
            check("erofs rename same dir noop", fs.exists("/d/f"))
        except Exception as exc:
            check("erofs rename same dir noop", False, str(exc)[:120])
        marker = b"PAYLOADMARKER_0123456789_ABCDEF"
        fs.write_file("/big.bin", marker * 80000)
        check("erofs big written", fs.read_file("/big.bin") == marker * 80000)
        fs.remove("/big.bin")
        check("erofs blocks stay device-sized after remove",
              int(fs.info()["blocks"]) == 4096, fs.info().get("blocks"))
        del fs
        raw = open(ep, "rb").read()
        check("erofs deleted data scrubbed", marker not in raw and len(raw) == 16 << 20,
              (marker in raw, len(raw)))
        fs = q.open(ep).filesystem()
        check("erofs reopen blocks", int(fs.info()["blocks"]) == 4096, fs.info().get("blocks"))
        check("erofs tail remove persisted", fs.exists("/d/f") and not fs.exists("/big.bin"))
        del fs

        # EROFS: uid/gid and mtime_nsec survive a rebuild.
        ep = os.path.join(td, "meta.img")
        q.mkfs(ep, "erofs", size=1 << 20, label="META")
        with open(ep, "r+b") as fh:
            fh.seek(1152 + 0x18)
            fh.write(struct.pack("<II", 123456, 789012))
            fh.seek(1152 + 0x28)
            fh.write(struct.pack("<I", 999))
        fs = q.open(ep, writable=True).filesystem()
        fs.write_file("/a.txt", b"a")
        del fs
        raw = open(ep, "rb").read()
        uid, gid = struct.unpack_from("<II", raw, 1152 + 0x18)
        nsec = struct.unpack_from("<I", raw, 1152 + 0x28)[0]
        compat = struct.unpack_from("<I", raw, 1024 + 0x08)[0]
        check("erofs uid/gid/nsec preserved", (uid, gid, nsec) == (123456, 789012, 999),
              (uid, gid, nsec))
        check("erofs mtime compat flag set", compat & 0x2 == 0x2, hex(compat))

        # ISO: tail scrub, PVD capacity, live/reopen info blocks, rename no-op.
        ip = os.path.join(td, "tail.iso")
        q.mkfs(ip, "iso", size=4 << 20, label="TAILISO")
        fs = q.open(ip, writable=True).filesystem()
        fs.mkdir("/d")
        fs.write_file("/d/f", b"x")
        try:
            fs.rename("/d", "/d")
            check("iso rename same dir noop", fs.exists("/d/f"))
        except Exception as exc:
            check("iso rename same dir noop", False, str(exc)[:120])
        fs.write_file("/big.bin", marker * 10000)
        fs.remove("/big.bin")
        check("iso blocks stay device-sized after remove",
              int(fs.info()["blocks"]) == 2048, fs.info().get("blocks"))
        del fs
        raw = open(ip, "rb").read()
        check("iso deleted data scrubbed", marker not in raw and len(raw) == 4 << 20,
              (marker in raw, len(raw)))
        pvd_l = struct.unpack_from("<I", raw, 16 * 2048 + 80)[0]
        pvd_b = struct.unpack_from(">I", raw, 16 * 2048 + 84)[0]
        check("iso pvd volume space matches device", pvd_l == pvd_b == 2048, (pvd_l, pvd_b))
        fs = q.open(ip).filesystem()
        check("iso reopen blocks", int(fs.info()["blocks"]) == 2048, fs.info().get("blocks"))
        del fs

        # ISO: reject mkfs on an image too small for the initial volume.
        tiny = os.path.join(td, "tiny.img")
        open(tiny, "wb").write(b"\0" * 1024)
        try:
            q.mkfs(tiny, "iso", force=True)
            check("iso tiny mkfs rejected", False, "mkfs succeeded")
        except Exception as exc:
            check("iso tiny mkfs rejected", "too small" in str(exc), str(exc)[:120])

        # ISO: Joliet surrogate pair is never split at the 62-unit limit.
        jp = os.path.join(td, "joliet.iso")
        q.mkfs(jp, "iso", size=2 << 20, label="JOLIET")
        fs = q.open(jp, writable=True).filesystem()
        long_name = "a" * 61 + "😀"
        fs.write_file("/" + long_name, b"surrogate")
        del fs
        raw = open(jp, "rb").read()
        check("iso joliet no lone high surrogate",
              struct.pack(">H", 0xD83D) not in raw,
              raw.find(struct.pack(">H", 0xD83D)))

        # CLI mkfs must accept erofs/iso/iso9660.
        env = os.environ.copy()
        cli_dir = os.path.abspath(os.path.join(HERE, "..", "cli"))
        env["PYTHONPATH"] = cli_dir + (os.pathsep + env["PYTHONPATH"] if env.get("PYTHONPATH") else "")
        for fstype, ext_name, kind in (("erofs", "cli.erofs", "erofs"),
                                       ("iso", "cli.iso", "iso9660"),
                                       ("iso9660", "cli2.iso", "iso9660")):
            target = os.path.join(td, ext_name)
            proc = subprocess.run([sys.executable, "-m", "qemu_fs_cli", "mkfs", target, fstype,
                                   "--size", "4M"], capture_output=True, text=True, env=env)
            ok = proc.returncode == 0
            if ok:
                try:
                    ok = q.open(target).filesystem().kind_name == kind
                except Exception:
                    ok = False
            check("cli mkfs %s" % fstype, ok, (proc.returncode, (proc.stdout + proc.stderr)[:120]))

        binp = os.path.abspath(os.path.join(HERE, "..", "target", "release", "qemu-fs"))
        if os.path.exists(binp):
            for fstype, ext_name, kind in (("erofs", "bin.erofs", "erofs"),
                                           ("iso", "bin.iso", "iso9660")):
                target = os.path.join(td, ext_name)
                proc = subprocess.run([binp, "mkfs", target, fstype, "--size", "4M"],
                                      capture_output=True, text=True)
                ok = proc.returncode == 0
                if ok:
                    try:
                        ok = q.open(target).filesystem().kind_name == kind
                    except Exception:
                        ok = False
                check("bin mkfs %s" % fstype, ok,
                      (proc.returncode, (proc.stdout + proc.stderr)[:120]))

        # External ISO edge cases via pycdlib.
        try:
            import pycdlib
        except Exception:
            pycdlib = None
        if pycdlib is not None:
            # Rock Ridge continuation area (CE): 180-char rr name.
            ce_path = os.path.join(td, "ce.iso")
            rr_long = "n" * 180
            iso = pycdlib.PyCdlib()
            iso.new(rock_ridge="1.09", joliet=3, vol_ident="CEISO")
            iso.add_fp(__import__("io").BytesIO(b"ce payload"), 10,
                       iso_path="/LONG.TXT;1", rr_name=rr_long, joliet_path="/long.txt")
            iso.write(ce_path)
            iso.close()
            fs = q.open(ce_path).filesystem()
            names = [e.name for e in fs.ls("/")]
            check("iso CE name read", rr_long in names and fs.read_file("/" + rr_long) == b"ce payload",
                  (len(names[0]) if names else 0, names[:2]))
            del fs

            # Malformed CE: inconsistent endian copies and out-of-bounds
            # continuation areas must raise a clear error, never corrupt data.
            ce_raw = bytearray(open(ce_path, "rb").read())
            ce_idx = ce_raw.find(b"CE\x1c\x01")
            check("iso CE record present", ce_idx > 0, ce_idx)
            if ce_idx > 0:
                bad = bytearray(ce_raw)
                bad[ce_idx + 27] ^= 1  # BE length no longer matches LE length
                bad_path = os.path.join(td, "ce_mismatch.iso")
                open(bad_path, "wb").write(bad)
                try:
                    q.open(bad_path).filesystem().ls("/")
                    check("iso CE endian mismatch rejected", False, "listed")
                except Exception as exc:
                    check("iso CE endian mismatch rejected",
                          "SUSP CE" in str(exc) or "inconsistent" in str(exc), str(exc)[:100])
                bad = bytearray(ce_raw)
                bad[ce_idx + 4:ce_idx + 8] = struct.pack("<I", 0x00ffffff)
                bad[ce_idx + 8:ce_idx + 12] = struct.pack(">I", 0x00ffffff)
                bad_path = os.path.join(td, "ce_oob.iso")
                open(bad_path, "wb").write(bad)
                try:
                    q.open(bad_path).filesystem().ls("/")
                    check("iso CE out-of-bounds rejected", False, "listed")
                except Exception as exc:
                    check("iso CE out-of-bounds rejected",
                          "SUSP CE" in str(exc) or "outside" in str(exc), str(exc)[:100])

            # Inconsistent PVD logical block size (LE != BE) rejected.
            normal = os.path.join(td, "lbs.iso")
            q.mkfs(normal, "iso", size=1 << 20)
            raw_n = bytearray(open(normal, "rb").read())
            raw_n[16 * 2048 + 131] ^= 1
            open(normal, "wb").write(raw_n)
            try:
                q.open(normal).filesystem().ls("/")
                check("iso logical block endian mismatch rejected", False, "opened")
            except Exception as exc:
                check("iso logical block endian mismatch rejected",
                      "logical block size" in str(exc), str(exc)[:100])

            # Non-2048 logical block size must be rejected clearly (or not misread).
            b512 = os.path.join(td, "b512.iso")
            iso = pycdlib.PyCdlib()
            iso.new(interchange_level=3, log_block_size=512, vol_ident="B512")
            iso.add_fp(__import__("io").BytesIO(b"x"), 1, iso_path="/A.TXT;1")
            iso.write(b512)
            iso.close()
            try:
                fs = q.open(b512).filesystem()
                got = fs.ls("/")
                check("iso non-2048 logical block rejected", False, "opened, entries=%r" % (got,))
            except Exception as exc:
                msg = str(exc)
                check("iso non-2048 logical block rejected",
                      "logical block size" in msg or "not recognized" in msg or "unsupported" in msg.lower(),
                      msg[:140])

            # Joliet trailing dot is a legal name, not an ISO version suffix.
            dot_path = os.path.join(td, "dot.iso")
            iso = pycdlib.PyCdlib()
            iso.new(joliet=3, vol_ident="DOTISO")
            iso.add_fp(__import__("io").BytesIO(b"dot"), 3, iso_path="/FILE.;1", joliet_path="/file.")
            iso.write(dot_path)
            iso.close()
            fs = q.open(dot_path).filesystem()
            names = [e.name for e in fs.ls("/")]
            check("iso joliet trailing dot preserved", "file." in names, names)
            del fs
    finally:
        shutil.rmtree(td, ignore_errors=True)


def t_erofs_chunk():
    """Chunk-based inodes map each chunk through the metadata index table."""
    print("erofs chunk")
    img = os.path.join(IMG, "erofs_chunk.img")
    if not os.path.exists(img):
        print("  SKIP erofs chunk (no erofs_chunk.img)")
        return
    fs = q.open(img).filesystem()
    check("erofs chunk kind", fs.kind_name == "erofs", fs.kind_name)
    check("erofs chunk big.bin", fs.read_file("/big.bin") == _erofs_big_bytes())
    check("erofs chunk nested", fs.read_file("/dir/nested.txt") == b"n" * 5000)
    check("erofs chunk hello", fs.read_file("/hello.txt") == b"hello erofs\n")
    check("erofs chunk many", len(fs.list("/many")) == 400)


def t_erofs_compressed():
    """LZ4-compressed erofs with compact indexes is decoded."""
    print("erofs compressed compact")
    img = os.path.join(IMG, "erofs_lz4.img")
    if not os.path.exists(img):
        print("  SKIP erofs compressed (no erofs_lz4.img)")
        return
    fs = q.open(img).filesystem()
    names = [e.name for e in fs.list("/")]
    check("erofs compressed list", "big.bin" in names and "many" in names, names)
    check("erofs compressed small file", fs.read_file("/hello.txt") == b"hello erofs\n")
    big = fs.read_file("/big.bin")
    check("erofs compressed 9000-byte file", len(big) == 9000 and big[0] == 0, len(big))
    nested = fs.read_file("/dir/nested.txt")
    check("erofs compressed 5000-byte file", len(nested) == 5000 and nested == b"n" * 5000)
    check("erofs compressed many dir", len(fs.list("/many")) == 400)


def t_erofs_compressed_full():
    """LZ4-compressed erofs with legacy/full indexes is decoded."""
    print("erofs compressed full")
    img = os.path.join(IMG, "erofs_lz4_full.img")
    if not os.path.exists(img):
        print("  SKIP erofs compressed full (no erofs_lz4_full.img)")
        return
    fs = q.open(img).filesystem()
    check("erofs full list", [e.name for e in fs.list("/")] ==
          ["hello.txt", "pattern.bin", "sub", "text.txt", "zeros.bin"],
          [e.name for e in fs.list("/")])
    pattern = fs.read_file("/pattern.bin")
    check("erofs full pattern", len(pattern) == 50000 and pattern[:8] == bytes([0, 7, 14, 21, 28, 35, 42, 49]))
    text = fs.read_file("/text.txt")
    check("erofs full text", len(text) == 90000 and text.startswith(b"The quick brown fox"))
    zeros = fs.read_file("/zeros.bin")
    check("erofs full zeros", zeros == b"\0" * 30000)
    nested = fs.read_file("/sub/nested.bin")
    check("erofs full nested", nested == b"abcdef" * 9000)


def t_erofs_lz4_no0pad():
    """Pclusters without LZ4_0PADDING may end in a literal run, not padding."""
    print("erofs compressed no-0padding")
    img = os.path.join(IMG, "erofs_lz4_no0pad.img")
    if not os.path.exists(img):
        print("  SKIP erofs no-0padding (no erofs_lz4_no0pad.img)")
        return
    fs = q.open(img).filesystem()
    check("erofs no0pad list",
          [e.name for e in fs.list("/")] ==
          ["big.bin", "dir", "empty", "hello.txt", "link", "many"],
          [e.name for e in fs.list("/")])
    check("erofs no0pad stat", fs.stat("/big.bin").size == 9000,
          fs.stat("/big.bin").size)
    check("erofs no0pad hello", fs.read_file("/hello.txt") == b"hello erofs\n")
    big = fs.read_file("/big.bin")
    check("erofs no0pad big size", len(big) == 9000, len(big))
    check("erofs no0pad big content",
          hashlib.sha256(big).hexdigest() ==
          "b5cf211eec2660ba27f391994aafead03efa8eda1fc8341c04332e3e33cc98e1",
          hashlib.sha256(big).hexdigest())
    nested = fs.read_file("/dir/nested.txt")
    check("erofs no0pad nested", nested == b"n" * 5000 and len(nested) == 5000, len(nested))
    check("erofs no0pad many", len(fs.list("/many")) == 400, len(fs.list("/many")))


def t_erofs_lz4_no0pad_over():
    """Legacy pclusters decoding past the extent are truncated, not refused."""
    print("erofs compressed no-0padding overlong pclusters")
    img = os.path.join(IMG, "erofs_lz4_no0pad_over.img")
    if not os.path.exists(img):
        print("  SKIP erofs no-0padding overlong (no erofs_lz4_no0pad_over.img)")
        return
    fs = q.open(img).filesystem()
    check("erofs no0pad overlong list",
          [e.name for e in fs.list("/")] ==
          ["big.bin", "dir", "empty", "hello.txt", "link", "many"],
          [e.name for e in fs.list("/")])
    # an 8 KiB zero stream behind a 4 KiB file: safe-partial decoding stops
    # when the requested extent is full.
    big = fs.read_file("/big.bin")
    check("erofs no0pad overlong match",
          len(big) == 4096 and big == b"\0" * 4096, (len(big), big[:8]))
    # a 200-literal stream behind a 100-byte file: the literal run is cut.
    nested = fs.read_file("/dir/nested.txt")
    check("erofs no0pad overlong literal", nested == b"A" * 100, nested[:16])


def t_erofs_lz4_0pad_over():
    """Zero-padded images keep the strict decoder: over-long tokens are refused."""
    print("erofs compressed 0padding overlong pclusters")
    img = os.path.join(IMG, "erofs_lz4_0pad_over.img")
    if not os.path.exists(img):
        print("  SKIP erofs 0padding overlong (no erofs_lz4_0pad_over.img)")
        return
    fs = q.open(img).filesystem()
    check("erofs 0pad overlong list",
          [e.name for e in fs.list("/")] ==
          ["big.bin", "dir", "empty", "hello.txt", "link", "many"],
          [e.name for e in fs.list("/")])
    for path, want in (("/big.bin", "match exceeds output"),
                       ("/dir/nested.txt", "literals out of bounds")):
        try:
            fs.read_file(path)
            check("erofs 0pad overlong %s refused" % path, False, "read went through")
        except Exception as exc:
            check("erofs 0pad overlong %s refused" % path, want in str(exc), str(exc)[:110])


def t_writable_guard():
    """Formats without a write path refuse writable opens; qcow2 now writes."""
    print("writable open guard")
    img = os.path.join(IMG, "qcow2_ext4.img")
    if not os.path.exists(img):
        print("  SKIP writable guard (no qcow2_ext4.img)")
        return
    fs = q.open(img).filesystem()
    check("qcow2 ext read-only open", fs.writable() is False, fs.writable())
    check("qcow2 ext list", [e.name for e in fs.list("/")] == ["lost+found", "small.txt"],
          [e.name for e in fs.list("/")])
    raw = q.open(os.path.join(IMG, "ext4_inline.img")).filesystem()
    check("qcow2 ext content", fs.read_file("/small.txt") == raw.read_file("/small.txt"))
    wimg = tempfile.mktemp(prefix="qfs_wguard_", suffix=".qcow2")
    shutil.copyfile(img, wimg)
    check("qcow2 writable open allowed",
          q.open(wimg, writable=True).filesystem().writable() is True)
    vmdk = os.path.join(IMG, "disk.vmdk")
    if os.path.exists(vmdk):
        wvmdk = tempfile.mktemp(prefix="qfs_wguard_", suffix=".vmdk")
        shutil.copyfile(vmdk, wvmdk)
        try:
            q.open(wvmdk, writable=True)
            check("vmdk writable refused", False, "open went through")
        except Exception as exc:
            check("vmdk writable refused",
                  "writable open is not supported" in str(exc), str(exc)[:110])
        os.unlink(wvmdk)
    rimg = tempfile.mktemp(prefix="qfs_wguard_", suffix=".img")
    shutil.copyfile(os.path.join(IMG, "ext4_inline.img"), rimg)
    check("raw writable still allowed",
          q.open(rimg, writable=True).filesystem().writable() is True)


def t_qcow2_write():
    """Writes through a qcow2 container land in the guest filesystem."""
    print("qcow2 write path")
    src = os.path.join(IMG, "qcow2_ext4.img")
    if not os.path.exists(src):
        print("  SKIP qcow2 write (no qcow2_ext4.img)")
        return
    td = tempfile.mkdtemp(prefix="qfs_qcow2_w_")
    try:
        work = os.path.join(td, "disk.qcow2")
        shutil.copy(src, work)
        before = os.path.getsize(work)
        fs = q.open(work, writable=True).filesystem()
        check("qcow2 write writable", fs.writable() is True, fs.writable())
        fs.write_text("/new.txt", "hello qcow2\n")
        fs.mkdir("/d")
        fs.write_text("/d/n.txt", "nested\n")
        fs.write_file("/small.txt", b"X" * 3000)
        fs.write_file("/big.bin", bytes(range(256)) * 200)
        check("qcow2 write list", [e.name for e in fs.list("/")] ==
              ["lost+found", "small.txt", "new.txt", "d", "big.bin"],
              [e.name for e in fs.list("/")])
        fs2 = q.open(work).filesystem()
        check("qcow2 reopen read-only", fs2.writable() is False)
        check("qcow2 new file", fs2.read_file("/new.txt") == b"hello qcow2\n",
              fs2.read_file("/new.txt"))
        check("qcow2 new dir file", fs2.read_file("/d/n.txt") == b"nested\n")
        small = fs2.read_file("/small.txt")
        check("qcow2 overwrite", small == b"X" * 3000, (len(small), small[:8]))
        big = fs2.read_file("/big.bin")
        check("qcow2 big file", big == bytes(range(256)) * 200, len(big))
        check("qcow2 grew", os.path.getsize(work) > before,
              (before, os.path.getsize(work)))
    finally:
        shutil.rmtree(td, ignore_errors=True)


def _qcow2_hdr(path):
    """Parse the qcow2 header fields the write tests need."""
    b = open(path, "rb").read()
    cs = 1 << struct.unpack_from(">I", b, 20)[0]
    return b, {
        "cs": cs,
        "size": struct.unpack_from(">Q", b, 24)[0],
        "l1_off": struct.unpack_from(">Q", b, 40)[0],
        "l1_size": struct.unpack_from(">I", b, 36)[0],
        "rc_off": struct.unpack_from(">Q", b, 48)[0],
        "rc_clusters": struct.unpack_from(">I", b, 56)[0],
        "nb": struct.unpack_from(">I", b, 60)[0],
        "snap_off": struct.unpack_from(">Q", b, 64)[0],
        "rc_width": 2 if struct.unpack_from(">I", b, 4)[0] < 3 else
                    1 << (struct.unpack_from(">I", b, 96)[0] - 3),
    }


def _qcow2_cluster(path, l1_off, l1_size, guest_ci, cluster_bits=16):
    """Read one guest cluster through an arbitrary L1 table."""
    b, h = _qcow2_hdr(path)
    cs = 1 << cluster_bits
    lb = cluster_bits - 3
    li = guest_ci >> lb
    slot = guest_ci & ((1 << lb) - 1)
    if li >= l1_size:
        return bytes(cs)
    l2 = struct.unpack_from(">Q", b, l1_off + 8 * li)[0] & 0x00fffffffffffe00
    if not l2:
        return bytes(cs)
    e = struct.unpack_from(">Q", b, l2 + 8 * slot)[0]
    off = e & 0x00fffffffffffe00
    if not off or e & (1 << 62):
        return bytes(cs)
    return b[off:off + cs]


def _qcow2_snapshots(path):
    """Walk the inline snapshot table: header, extra data, id, name."""
    b, h = _qcow2_hdr(path)
    out = []
    pos = h["snap_off"]
    for _ in range(h["nb"]):
        pos = (pos + 7) & ~7
        l1_off = struct.unpack_from(">Q", b, pos)[0]
        l1_size = struct.unpack_from(">I", b, pos + 8)[0]
        id_sz = struct.unpack_from(">H", b, pos + 12)[0]
        name_sz = struct.unpack_from(">H", b, pos + 14)[0]
        vm = struct.unpack_from(">I", b, pos + 32)[0]
        extra = struct.unpack_from(">I", b, pos + 36)[0]
        if extra >= 8:
            vm = struct.unpack_from(">Q", b, pos + 40)[0]
        id_off = pos + 40 + extra
        name_off = id_off + id_sz
        out.append({
            "hdr_off": pos,
            "l1_off": l1_off,
            "l1_size": l1_size,
            "id": b[id_off:id_off + id_sz].decode(),
            "name": b[name_off:name_off + name_sz].decode(),
            "vm_state": vm,
        })
        pos = name_off + name_sz
    return out


def _qcow2_rc(path):
    """Host cluster -> refcount, for every nonzero entry."""
    b, h = _qcow2_hdr(path)
    cs = h["cs"]
    entries = cs // h["rc_width"]
    rc = {}
    for i in range(h["rc_clusters"] * cs // 8):
        blk = struct.unpack_from(">Q", b, h["rc_off"] + 8 * i)[0] & 0x00fffffffffffe00
        if not blk:
            continue
        for j in range(entries):
            v = struct.unpack_from(">H", b, blk + 2 * j)[0]
            if v:
                rc[i * entries + j] = v
    return rc


def _qcow2_virtual(path, l1_off, l1_size, cluster_bits=16):
    """Rebuild a virtual image from an L1 table (no compression support)."""
    b, h = _qcow2_hdr(path)
    cs = 1 << cluster_bits
    out = bytearray(h["size"])
    slots = cs // 8
    for li in range(l1_size):
        e = struct.unpack_from(">Q", b, l1_off + 8 * li)[0] & 0x00fffffffffffe00
        if not e:
            continue
        for slot in range(slots):
            le = struct.unpack_from(">Q", b, e + 8 * slot)[0]
            off = le & 0x00fffffffffffe00
            if off and not le & (1 << 62):
                guest = (li * slots + slot) * cs
                if guest < len(out):
                    out[guest:guest + cs] = b[off:off + cs]
    return bytes(out)


def _qcow2_refcheck(path):
    """Count every reference reachable from the current and snapshot L1s and
    compare against the stored refcounts. Returns a list of mismatches."""
    from collections import Counter
    b, h = _qcow2_hdr(path)
    cs = h["cs"]
    rc = _qcow2_rc(path)
    refs = Counter()
    rc_entries = cs // 8

    def chain(l1_off, l1_size):
        for i in range((l1_size * 8 + cs - 1) // cs):
            refs[(l1_off // cs) + i] += 1
        for li in range(l1_size):
            e = struct.unpack_from(">Q", b, l1_off + 8 * li)[0] & 0x00fffffffffffe00
            if not e:
                continue
            refs[e // cs] += 1
            for slot in range(rc_entries):
                le = struct.unpack_from(">Q", b, e + 8 * slot)[0]
                off = le & 0x00fffffffffffe00
                if off:
                    refs[off // cs] += 1

    refs[0] += 1  # header cluster
    chain(h["l1_off"], h["l1_size"])
    for i in range(h["rc_clusters"] * cs // 8):
        blk = struct.unpack_from(">Q", b, h["rc_off"] + 8 * i)[0] & 0x00fffffffffffe00
        if blk:
            refs[blk // cs] += 1
    for i in range(h["rc_clusters"]):
        refs[(h["rc_off"] // cs) + i] += 1
    snaps = _qcow2_snapshots(path)
    for off in {s["hdr_off"] // cs for s in snaps}:
        refs[off] += 1
    for s in snaps:
        chain(s["l1_off"], s["l1_size"])
    bad = []
    for ci in sorted(set(rc) | set(refs)):
        if refs.get(ci, 0) != rc.get(ci, 0):
            bad.append((ci, refs.get(ci, 0), rc.get(ci, 0)))
    return bad


def t_qcow2_snapshot_l2():
    """A snapshot sharing the L2 table must survive a write (L2 COW)."""
    print("qcow2 snapshot L2 COW")
    src = os.path.join(IMG, "qcow2_ext4_snap.img")
    raw_path = os.path.join(IMG, "ext4_inline.img")
    if not os.path.exists(src):
        print("  SKIP qcow2 snapshot (no qcow2_ext4_snap.img)")
        return
    raw = open(raw_path, "rb").read()
    td = tempfile.mkdtemp(prefix="qfs_qcow2_snap_")
    try:
        work = os.path.join(td, "disk.qcow2")
        shutil.copy(src, work)
        det = q.open(work).info()["details"]
        check("qcow2 snapshot metadata",
              det.get("snapshot[0]") == "before (snap, vm_state=4096 bytes)",
              det.get("snapshot[0]"))
        b, h = _qcow2_hdr(work)
        snap_l1 = struct.unpack_from(">Q", b, h["snap_off"])[0]
        old_snap_l2 = struct.unpack_from(">Q", b, snap_l1)[0] & 0x00fffffffffffe00
        fs = q.open(work, writable=True).filesystem()
        fs.write_text("/snapwrite.txt", "snapshot stays untouched\n")
        fs.write_text("/small.txt", "changed by qcow2\n")
        fs2 = q.open(work).filesystem()
        check("qcow2 snapshot write visible", fs2.read_file("/snapwrite.txt") ==
              b"snapshot stays untouched\n", fs2.read_file("/snapwrite.txt"))
        check("qcow2 snapshot overwrite visible", fs2.read_file("/small.txt") ==
              b"changed by qcow2\n", fs2.read_file("/small.txt"))
        b, h = _qcow2_hdr(work)
        cur_l2 = struct.unpack_from(">Q", b, h["l1_off"])[0] & 0x00fffffffffffe00
        new_snap_l2 = struct.unpack_from(">Q", b, h["snap_off"])[0]
        check("qcow2 snapshot L1 intact",
              struct.unpack_from(">Q", b, new_snap_l2)[0] & 0x00fffffffffffe00 == old_snap_l2)
        check("qcow2 shared L2 copied", cur_l2 != old_snap_l2, (cur_l2, old_snap_l2))
        check("qcow2 snapshot bytes unchanged",
              _qcow2_virtual(work, new_snap_l2, h["l1_size"]) == raw)
        rc = _qcow2_rc(work)
        check("qcow2 old L2 refcount", rc.get(old_snap_l2 // h["cs"]) == 1,
              rc.get(old_snap_l2 // h["cs"]))
        check("qcow2 new L2 refcount", rc.get(cur_l2 // h["cs"]) == 1,
              rc.get(cur_l2 // h["cs"]))
        check("qcow2 refcounts balanced", _qcow2_refcheck(work) == [],
              _qcow2_refcheck(work)[:4])
    finally:
        shutil.rmtree(td, ignore_errors=True)


def t_qcow2_sparse_l1():
    """A zero L1 entry reads as zeros/backing and accepts partial writes."""
    print("qcow2 sparse L1")
    src = os.path.join(IMG, "qcow2_sparse_l1.img")
    if not os.path.exists(src):
        print("  SKIP qcow2 sparse L1 (no qcow2_sparse_l1.img)")
        return
    td = tempfile.mkdtemp(prefix="qfs_qcow2_sparse_")
    try:
        work = os.path.join(td, "disk.qcow2")
        shutil.copy(src, work)
        off = 512 << 20
        img = q.open(work, writable=True)
        check("qcow2 sparse L1 zero read", img.read(off, 4096) == bytes(4096))
        img.write(off, b"W" * 4096)
        check("qcow2 sparse L1 write", img.read(off, 4096) == b"W" * 4096)
        img2 = q.open(work)
        check("qcow2 sparse L1 reopen", img2.read(off, 4096) == b"W" * 4096)
        check("qcow2 sparse L1 low offset", img2.read(0, 4096) == bytes(4096))
        check("qcow2 sparse L1 grew", os.path.getsize(work) > 4 * 65536,
              os.path.getsize(work))
        check("qcow2 sparse refcounts", _qcow2_refcheck(work) == [],
              _qcow2_refcheck(work)[:4])
    finally:
        shutil.rmtree(td, ignore_errors=True)


def t_qcow2_cross_refblock():
    """Allocating a cluster in a new refcount block must not recurse forever."""
    print("qcow2 cross refcount block")
    src = os.path.join(IMG, "qcow2_full_512.img")
    if not os.path.exists(src):
        print("  SKIP qcow2 cross refblock (no qcow2_full_512.img)")
        return
    td = tempfile.mkdtemp(prefix="qfs_qcow2_cross_")
    try:
        work = os.path.join(td, "disk.qcow2")
        shutil.copy(src, work)
        before = os.path.getsize(work)
        img = q.open(work, writable=True)
        for i in range(10):
            img.write((256 + i) * 512, bytes([0x41 + i]) * 512)
        check("qcow2 cross write read back",
              all(img.read((256 + i) * 512, 512) == bytes([0x41 + i]) * 512
                  for i in range(10)))
        img2 = q.open(work)
        check("qcow2 cross reopen",
              all(img2.read((256 + i) * 512, 512) == bytes([0x41 + i]) * 512
                  for i in range(10)))
        check("qcow2 cross grew", os.path.getsize(work) > before,
              (before, os.path.getsize(work)))
        rc = _qcow2_rc(work)
        check("qcow2 cross refcount",
              all(rc.get(256 + i) == 1 for i in range(10)),
              [rc.get(256 + i) for i in range(10)])
        check("qcow2 cross balanced", _qcow2_refcheck(work) == [],
              _qcow2_refcheck(work)[:4])
    finally:
        shutil.rmtree(td, ignore_errors=True)


def t_qcow2_snapshot_multi():
    """Three snapshots (extra=24/16/8) share one L2; writes must keep all."""
    print("qcow2 multiple snapshots")
    src = os.path.join(IMG, "qcow2_ext4_snap_multi.img")
    raw_path = os.path.join(IMG, "ext4_inline.img")
    if not os.path.exists(src):
        print("  SKIP qcow2 multi snapshot (no qcow2_ext4_snap_multi.img)")
        return
    raw = open(raw_path, "rb").read()
    td = tempfile.mkdtemp(prefix="qfs_qcow2_multisnap_")
    try:
        work = os.path.join(td, "disk.qcow2")
        shutil.copy(src, work)
        det = q.open(work).info()["details"]
        check("qcow2 multi snapshot metadata",
              [det.get("snapshot[0]"), det.get("snapshot[1]"),
               det.get("snapshot[2]")] ==
              ["before (snap, vm_state=4096 bytes)",
               "legacy (old, vm_state=8192 bytes)",
               "ancient (old8, vm_state=2048 bytes)"],
              [det.get("snapshot[0]"), det.get("snapshot[1]"),
               det.get("snapshot[2]")])
        snaps = _qcow2_snapshots(work)
        b, h = _qcow2_hdr(work)
        old_l2 = struct.unpack_from(">Q", b, snaps[0]["l1_off"])[0] & 0x00fffffffffffe00
        fs = q.open(work, writable=True).filesystem()
        fs.write_text("/snapwrite.txt", "multi snapshot write\n")
        fs.write_text("/small.txt", "overwritten\n")
        fs2 = q.open(work).filesystem()
        check("qcow2 multi write visible", fs2.read_file("/snapwrite.txt") ==
              b"multi snapshot write\n")
        for i, sn in enumerate(snaps):
            check("qcow2 multi snapshot %d unchanged" % i,
                  _qcow2_virtual(work, sn["l1_off"], sn["l1_size"]) == raw)
        b, h = _qcow2_hdr(work)
        cur_l2 = struct.unpack_from(">Q", b, h["l1_off"])[0] & 0x00fffffffffffe00
        check("qcow2 multi L2 copied", cur_l2 != old_l2, (cur_l2, old_l2))
        check("qcow2 multi refcounts", _qcow2_refcheck(work) == [],
              _qcow2_refcheck(work)[:4])
    finally:
        shutil.rmtree(td, ignore_errors=True)


def t_qcow2_multi_l1():
    """l1_size=2 with two distinct shared L2 tables; COW is per L1 entry."""
    print("qcow2 multi-L1 COW")
    src = os.path.join(IMG, "qcow2_multi_l1.img")
    if not os.path.exists(src):
        print("  SKIP qcow2 multi-L1 (no qcow2_multi_l1.img)")
        return
    td = tempfile.mkdtemp(prefix="qfs_qcow2_multil1_")
    try:
        work = os.path.join(td, "disk.qcow2")
        shutil.copy(src, work)
        cs = 1 << 16
        high = 512 << 20
        det = q.open(work).info()["details"]
        check("qcow2 multi-L1 metadata",
              det.get("snapshot[0]") == "legacy (snap, vm_state=4096 bytes)",
              det.get("snapshot[0]"))
        img = q.open(work, writable=True)
        check("qcow2 multi-L1 low A", img.read(0, cs) == b"A" * cs)
        check("qcow2 multi-L1 high B", img.read(high, cs) == b"B" * cs)
        b, h = _qcow2_hdr(work)
        old_l1 = [struct.unpack_from(">Q", b, h["l1_off"] + 8 * i)[0] &
                  0x00fffffffffffe00 for i in range(2)]
        img.write(high, b"C" * cs)
        img2 = q.open(work)
        check("qcow2 multi-L1 low stays A", img2.read(0, cs) == b"A" * cs)
        check("qcow2 multi-L1 high now C", img2.read(high, cs) == b"C" * cs)
        b, h = _qcow2_hdr(work)
        cur_l1 = [struct.unpack_from(">Q", b, h["l1_off"] + 8 * i)[0] &
                  0x00fffffffffffe00 for i in range(2)]
        check("qcow2 multi-L1 L1[0] untouched", cur_l1[0] == old_l1[0],
              (cur_l1[0], old_l1[0]))
        check("qcow2 multi-L1 L1[1] copied", cur_l1[1] != old_l1[1],
              (cur_l1[1], old_l1[1]))
        snap = _qcow2_snapshots(work)[0]
        check("qcow2 multi-L1 snapshot L1 intact",
              [struct.unpack_from(">Q", b, snap["l1_off"] + 8 * i)[0] &
               0x00fffffffffffe00 for i in range(2)] == old_l1)
        check("qcow2 multi-L1 snapshot low A",
              _qcow2_cluster(work, snap["l1_off"], snap["l1_size"], 0) == b"A" * cs)
        check("qcow2 multi-L1 snapshot high B",
              _qcow2_cluster(work, snap["l1_off"], snap["l1_size"], high // cs) == b"B" * cs)
        rc = _qcow2_rc(work)
        check("qcow2 multi-L1 old L2B count",
              rc.get(old_l1[1] // cs) == 1, rc.get(old_l1[1] // cs))
        check("qcow2 multi-L1 new L2B count",
              rc.get(cur_l1[1] // cs) == 1, rc.get(cur_l1[1] // cs))
        check("qcow2 multi-L1 refcounts", _qcow2_refcheck(work) == [],
              _qcow2_refcheck(work)[:4])
    finally:
        shutil.rmtree(td, ignore_errors=True)

def t_erofs_compact_14bit():
    """COMPACTED_2B is only valid with 4 KiB clusters; other sizes are refused."""
    print("erofs compact index cluster size")
    img = os.path.join(IMG, "erofs_compact_14bit.img")
    if not os.path.exists(img):
        print("  SKIP erofs compact 14-bit (no erofs_compact_14bit.img)")
        return
    fs = q.open(img).filesystem()
    for label, fn in (("list", lambda: fs.list("/")),
                      ("stat", lambda: fs.stat("/big.bin")),
                      ("read", lambda: fs.read_file("/big.bin"))):
        try:
            fn()
            check("erofs 2-byte-index clusterbits refused (%s)" % label,
                  False, "call went through")
        except Exception as exc:
            check("erofs 2-byte-index clusterbits refused (%s)" % label,
                  "2-byte compact indexes" in str(exc), str(exc)[:110])


def t_erofs_extended():
    """64-byte extended inodes carry a real mtime; compact ones inherit build_time."""
    print("erofs extended inode")
    img = os.path.join(IMG, "erofs_ext.img")
    if not os.path.exists(img):
        print("  SKIP erofs extended (no erofs_ext.img)")
        return
    fs = q.open(img).filesystem()
    check("erofs extended root", sorted(e.name for e in fs.list("/"))[:2] == ["big.bin", "dir"])
    check("erofs extended big.bin", fs.read_file("/big.bin") == _erofs_big_bytes())
    mt = fs.stat("/hello.txt").mtime
    check("erofs extended mtime", bool(mt) and "1970" not in str(mt), str(mt))


def t_erofs_hardening():
    """Malformed images must produce ordinary errors, not panics or huge allocs."""
    print("erofs malformed images")
    img = os.path.join(IMG, "erofs.img")
    if not os.path.exists(img):
        print("  SKIP erofs malformed (no erofs.img)")
        return
    td = tempfile.mkdtemp(prefix="qfs_erofs_bad_")
    try:
        # inline tail may not cross the block that holds the inode
        b = bytearray(open(img, "rb").read())
        hello = _erofs_find(b, "/hello.txt")
        struct.pack_into("<I", b, _erofs_inode(b, hello)[0] + 8, 0x301)
        _erofs_reseal(b)
        p = os.path.join(td, "cross.img")
        open(p, "wb").write(b)
        try:
            q.open(p).filesystem().read_file("/hello.txt")
            check("erofs inline cross-block refused", False, "read went through")
        except Exception as exc:
            check("erofs inline cross-block refused",
                  "cross block boundary" in str(exc), str(exc)[:110])

        # a huge i_size must be rejected before vec![0; size]
        b = bytearray(open(img, "rb").read())
        struct.pack_into("<I", b, _erofs_inode(b, hello)[0] + 8, 0xFFFFFFFF)
        _erofs_reseal(b)
        p = os.path.join(td, "huge.img")
        open(p, "wb").write(b)
        try:
            fs = q.open(p).filesystem()
            fs.read_file("/hello.txt")
            check("erofs huge i_size refused", False, "read went through")
        except Exception as exc:
            check("erofs huge i_size refused",
                  "exceeds device size" in str(exc), str(exc)[:110])

        # unknown incompat feature bits are refused up front
        b = bytearray(open(img, "rb").read())
        struct.pack_into("<I", b, 1024 + 0x50, 0x100)
        _erofs_reseal(b)
        p = os.path.join(td, "feature.img")
        open(p, "wb").write(b)
        try:
            q.open(p).filesystem().list("/")
            check("erofs unknown feature refused", False, "listing went through")
        except Exception as exc:
            check("erofs unknown feature refused",
                  "unknown feature_incompat" in str(exc), str(exc)[:110])

        # extended inode mtime is 64-bit and must not be truncated to u32
        ext = os.path.join(IMG, "erofs_ext.img")
        if os.path.exists(ext):
            b = bytearray(open(ext, "rb").read())
            hello = _erofs_find(b, "/hello.txt")
            off, version, *_ = _erofs_inode(b, hello)
            check("erofs extended helper sees 64-byte inode", version == 1, version)
            struct.pack_into("<Q", b, off + 0x20, 0x100000000)
            _erofs_reseal(b)
            p = os.path.join(td, "mtime64.img")
            open(p, "wb").write(b)
            mt = q.open(p).filesystem().stat("/hello.txt").mtime
            check("erofs extended mtime keeps 64 bits", str(mt).startswith("2106-02-07"), str(mt))
    finally:
        shutil.rmtree(td, ignore_errors=True)


def t_erofs_chunk_paths():
    """Multi-chunk files, chunk boundaries, holes and 8-byte chunk indexes."""
    print("erofs chunk paths")
    multi = os.path.join(IMG, "erofs_chunk_multi.img")
    if os.path.exists(multi):
        fs = q.open(multi).filesystem()
        chunky = bytes((i * 7) % 251 for i in range(40000))
        check("erofs chunk multi size", fs.stat("/chunky.bin").size == 40000)
        check("erofs chunk multi data", fs.read_file("/chunky.bin") == chunky)
        sparse = b"S" * 4096 + b"\0" * 4096 + b"T" * 4096
        check("erofs chunk sparse file", fs.read_file("/sparse.bin") == sparse)
    else:
        print("  SKIP erofs chunk multi (no erofs_chunk_multi.img)")

    indexed = os.path.join(IMG, "erofs_chunk_idx.img")
    if os.path.exists(indexed):
        fs = q.open(indexed).filesystem()
        check("erofs chunk idx listing", [e.name for e in fs.list("/")] == ["file"])
        expect = b"A" * 4096 + b"\0" * 4096 + b"B" * 4096
        check("erofs chunk idx 8-byte entries", fs.read_file("/file") == expect)
        check("erofs chunk idx hole size", fs.stat("/file").size == 12288)

        # a non-zero device_id must not silently read the primary device
        try:
            b = bytearray(open(indexed, "rb").read())
            nid = _erofs_find(b, "/file")
            off, _ver, _layout, isize, _size, xattr, _raw = _erofs_inode(b, nid)
            table = ((off + isize + xattr + 7) // 8) * 8
            struct.pack_into("<H", b, table + 2, 1)
            td = tempfile.mkdtemp(prefix="qfs_erofs_dev_")
            try:
                p = os.path.join(td, "dev.img")
                open(p, "wb").write(b)
                q.open(p).filesystem().read_file("/file")
                check("erofs chunk non-zero device refused", False, "read went through")
            finally:
                shutil.rmtree(td, ignore_errors=True)
        except Exception as exc:
            check("erofs chunk non-zero device refused",
                  "multi-device" in str(exc), str(exc)[:110])
    else:
        print("  SKIP erofs chunk idx (no erofs_chunk_idx.img)")

    sparse = os.path.join(IMG, "erofs_chunk_sparse.img")
    if os.path.exists(sparse):
        fs = q.open(sparse).filesystem()
        check("erofs chunk sparse listing", [e.name for e in fs.list("/")] == ["h"])
        check("erofs chunk sparse logical size", fs.stat("/h").size == 0x100000)
        data = fs.read_file("/h")
        check("erofs chunk sparse read (1 data chunk + 255 holes)",
              len(data) == 0x100000 and data[:4096] == b"A" * 4096
              and data[4096:] == bytes(0x100000 - 4096), len(data))
    else:
        print("  SKIP erofs chunk sparse (no erofs_chunk_sparse.img)")


def t_erofs_alloc_limit():
    """Huge/edge i_size must fail normally under a 96 MiB address-space limit."""
    print("erofs allocation limits")
    img = os.path.join(IMG, "erofs.img")
    if not os.path.exists(img):
        print("  SKIP erofs alloc limit (no erofs.img)")
        return
    try:
        import resource  # noqa: F401
    except ImportError:
        print("  SKIP erofs alloc limit (no resource module)")
        return
    base = bytearray(open(img, "rb").read())
    hello = _erofs_find(base, "/hello.txt")
    off = _erofs_inode(base, hello)[0]
    td = tempfile.mkdtemp(prefix="qfs_erofs_lim_")
    child = """
import resource, sys
try:
    resource.setrlimit(resource.RLIMIT_AS, (96 << 20, 96 << 20))
except (ValueError, OSError):
    pass
import qemu_fs
try:
    data = qemu_fs.open(sys.argv[1]).filesystem().read_file(sys.argv[2])
    print("READ", len(data))
except BaseException as exc:
    print("ERR", type(exc).__name__, str(exc)[:140])
"""
    try:
        for fmt, name, needle in ((4, "inline.img", "cross block boundary"),
                                  (0, "plain.img", "cannot allocate")):
            b = bytearray(base)
            struct.pack_into("<H", b, off, fmt)
            struct.pack_into("<I", b, off + 8, 0x08000000)
            struct.pack_into("<I", b, off + 16, 0)
            _erofs_reseal(b)
            p = os.path.join(td, name)
            with open(p, "wb") as f:
                f.write(b)
                f.truncate(0x08000000)      # sparse: i_size == device size
            r = subprocess.run([sys.executable, "-c", child, p, "/hello.txt"],
                               capture_output=True, text=True, timeout=120)
            ok = (r.returncode == 0 and "ERR" in r.stdout and needle in r.stdout
                  and "READ" not in r.stdout)
            check("erofs alloc limit %s" % name.split(".")[0], ok,
                  "rc=%s out=%r err=%r" % (r.returncode, r.stdout.strip()[:100],
                                           r.stderr.strip()[-100:]))

        # chunk branch must validate table entries before allocating 128 MiB
        cimg = os.path.join(IMG, "erofs_chunk_idx.img")
        if os.path.exists(cimg):
            b = bytearray(open(cimg, "rb").read())
            nid = _erofs_find(b, "/file")
            off, _ver, _layout, isize, _size, xattr, _raw = _erofs_inode(b, nid)
            struct.pack_into("<I", b, off + 8, 0x08000000)
            table = ((off + isize + xattr + 7) // 8) * 8
            if len(b) < 0x80000:
                b.extend(bytes(0x80000 - len(b)))
            for i in range(32768):
                struct.pack_into("<HH", b, table + i * 8, 0, 1 if i == 0 else 0)
                struct.pack_into("<I", b, table + i * 8 + 4, 2 if i == 0 else 0xFFFFFFFF)
            p = os.path.join(td, "chunk.img")
            open(p, "wb").write(b)
            r = subprocess.run([sys.executable, "-c", child, p, "/file"],
                               capture_output=True, text=True, timeout=120)
            ok = (r.returncode == 0 and "ERR" in r.stdout
                  and "multi-device" in r.stdout and "cannot allocate" not in r.stdout)
            check("erofs alloc limit chunk table first", ok,
                  "rc=%s out=%r err=%r" % (r.returncode, r.stdout.strip()[:110],
                                           r.stderr.strip()[-100:]))
    finally:
        shutil.rmtree(td, ignore_errors=True)



def t_erofs_nid64():
    """A dirent nid above 2^32 must resolve to the right inode (sparse image)."""
    print("erofs 64-bit nid")
    td = tempfile.mkdtemp(prefix="qfs_erofs_nid64_")
    p = os.path.join(td, "nid64.img")
    bs = 4096
    nid = 0x100000000
    try:
        with open(p, "wb") as f:
            sb = bytearray(128)
            struct.pack_into("<I", sb, 0, 0xE0F5E1E2)
            sb[0x0C] = 12
            struct.pack_into("<H", sb, 0x0E, 36)
            struct.pack_into("<Q", sb, 0x10, 2)
            struct.pack_into("<I", sb, 0x24, 4)
            struct.pack_into("<I", sb, 0x28, 0)
            f.seek(1024)
            f.write(sb)
            root_off = 36 * 32
            root = bytearray(32)
            struct.pack_into("<H", root, 0, 2 << 1)   # flat inline
            struct.pack_into("<H", root, 4, 0o040755)
            struct.pack_into("<I", root, 8, 40)
            f.seek(root_off)
            f.write(root)
            d = bytearray(40)
            for i, (child, nameoff, ftype) in enumerate(((36, 36, 2), (36, 37, 2), (nid, 39, 1))):
                struct.pack_into("<Q", d, i * 12, child)
                struct.pack_into("<H", d, i * 12 + 8, nameoff)
                d[i * 12 + 10] = ftype
            d[36:40] = b"...h"                   # "." + ".." + "h"
            f.seek(root_off + 32)
            f.write(d)
            f.seek(nid * 32)
            fi = bytearray(32)
            struct.pack_into("<H", fi, 4, 0o100644)
            struct.pack_into("<I", fi, 8, 5)
            struct.pack_into("<I", fi, 16, 2)
            f.write(fi)
            f.seek(2 * bs)
            f.write(b"hello")
            f.truncate(nid * 32 + 32)
    except OSError as exc:
        print("  SKIP erofs nid64 (%s)" % exc)
        shutil.rmtree(td, ignore_errors=True)
        return
    try:
        fs = q.open(p).filesystem()
        check("erofs nid64 listing", [e.name for e in fs.list("/")] == ["h"])
        check("erofs nid64 stat", fs.stat("/h").size == 5)
        check("erofs nid64 read", fs.read_file("/h") == b"hello")
    finally:
        shutil.rmtree(td, ignore_errors=True)


def t_api_contract():
    print("api contract")
    td = tempfile.mkdtemp(prefix="qfs_api_")
    try:
        src = os.path.join(td, "host")
        os.mkdir(src)
        script = os.path.join(src, "x.sh")
        with open(script, "w") as f:
            f.write("#!/bin/sh\necho hi\n")
        os.chmod(script, 0o755)
        os.utime(script, (1700000000, 1700000000))
        sub = os.path.join(src, "sub")
        os.mkdir(sub)
        with open(os.path.join(sub, "nested.txt"), "w") as f:
            f.write("nested\n")
        os.symlink("x.sh", os.path.join(src, "link"))
        long_target = "d" * 70
        os.symlink(long_target, os.path.join(src, "longlink"))
        os.symlink("/usr/lib", os.path.join(src, "abslink"))
        os.chmod(src, 0o700)
        os.utime(sub, (1700000100, 1700000100))
        os.utime(src, (1700000200, 1700000200))

        img_path = os.path.join(td, "ext4.img")
        shutil.copyfile(os.path.join(IMG, "ext4_inline.img"), img_path)
        img = q.open(img_path, writable=True)
        fs = img.filesystem()
        ecaps = fs.capabilities()
        check("ext4 capabilities create/remove",
              ecaps.get("create") is True and ecaps.get("remove") is True and
              ecaps.get("open_writable") is True, str(ecaps))
        check("ext4 supports remove", fs.supports("remove") is True)
        n = fs.import_tree(src)
        check("import_tree count", n == 5, str(n))
        st = fs.stat("/x.sh")
        check("import keeps exec bit", (st.mode & 0o777) == 0o755, str(st.mode))
        check("import keeps mtime", st.mtime == "2023-11-14 22:13:20 UTC", st.mtime)
        check("import dir mtime", fs.stat("/sub").mtime == "2023-11-14 22:15:00 UTC",
              fs.stat("/sub").mtime)
        check("import root mode", (fs.stat("/").mode & 0o777) == 0o700,
              oct(fs.stat("/").mode))
        check("import root mtime", fs.stat("/").mtime == "2023-11-14 22:16:40 UTC",
              fs.stat("/").mtime)
        check("import nested file", fs.read_text("/sub/nested.txt") == "nested\n")
        check("import symlink exists", fs.stat("/link", follow=False).is_symlink)
        check("import symlink target", fs.read_link("/link") == "x.sh",
              str(fs.read_link("/link")))
        check("import long symlink target", fs.read_link("/longlink") == "d" * 70,
              str(fs.read_link("/longlink")))
        check("import absolute symlink target", fs.read_link("/abslink") == "/usr/lib",
              str(fs.read_link("/abslink")))

        out = os.path.join(td, "out")
        n = fs.extract(out, allow_symlinks=True, allow_absolute_symlinks=True)
        check("extract count", n == 6, str(n))
        check("extract nested", open(os.path.join(out, "sub", "nested.txt")).read() == "nested\n")
        check("extract symlink", os.path.islink(os.path.join(out, "link")))
        check("extract absolute symlink", os.readlink(os.path.join(out, "abslink")) == "/usr/lib")
        try:
            fs.extract(os.path.join(td, "out2"), allow_symlinks=True)
            check("extract rejects absolute by default", False, "extract went through")
        except (RuntimeError, OSError) as e:
            check("extract rejects absolute by default", "absolute symlink target" in str(e), str(e)[:90])
        check("extract root mode", (os.stat(out).st_mode & 0o777) == 0o700, oct(os.stat(out).st_mode))
        check("extract root mtime", int(os.stat(out).st_mtime) == 1700000200, str(os.stat(out).st_mtime))
        hst = os.stat(os.path.join(out, "x.sh"))
        check("extract restores mode", (hst.st_mode & 0o777) == 0o755, oct(hst.st_mode))
        check("extract restores mtime", int(hst.st_mtime) == 1700000000, str(hst.st_mtime))
        check("extract dir mtime", int(os.stat(os.path.join(out, "sub")).st_mtime) == 1700000100)

        fs.create("/made.sh", b"#!/bin/sh\n", mode=0o755)
        check("create mode", (fs.stat("/made.sh").mode & 0o777) == 0o755)
        fs.mkdir("/made_dir", mode=0o700)
        check("mkdir mode", (fs.stat("/made_dir").mode & 0o777) == 0o700)
        fs.write_file("/made.sh", b"#!/bin/sh\necho bye\n", mode=0o700)
        check("write_file mode update", (fs.stat("/made.sh").mode & 0o777) == 0o700)

        fs.create("/gbk.txt", "中文".encode("gbk"))
        check("read_text gbk", fs.read_text("/gbk.txt", encoding="gbk") == "中文")
        try:
            fs.read_text("/gbk.txt")
            check("read_text strict utf-8", False, "decoded gbk as utf-8")
        except UnicodeDecodeError:
            check("read_text strict utf-8", True)
        try:
            fs.create("/str.txt", "text")
            check("create str friendly error", False, "str accepted")
        except (RuntimeError, OSError) as exc:
            check("create str friendly error", "data must be bytes" in str(exc), str(exc)[:90])
        check("create str wrote nothing", not fs.exists("/str.txt"))
        try:
            fs.write_file("/str2.txt", "text")
            check("write_file str friendly error", False, "str accepted")
        except (RuntimeError, OSError) as exc:
            check("write_file str friendly error", "data must be bytes" in str(exc), str(exc)[:90])

        size = img.info()["size"]
        size = int(size) if not isinstance(size, int) else size
        try:
            img.read(size, 16)
            check("read past eof raises", False)
        except (RuntimeError, OSError) as e:
            check("read past eof raises", "past the image size" in str(e), str(e))
        padded = img.read(size, 16, allow_past_eof=True)
        check("read past eof explicit pad", padded == b"\0" * 16)
        try:
            img.read_sector(size // 512, 1)
            check("read_sector past eof raises", False)
        except (RuntimeError, OSError) as e:
            check("read_sector past eof raises", "past the image size" in str(e))

        try:
            fs.walk("/", max_depth=0)
            check("walk depth 0 raises", False)
        except (RuntimeError, OSError) as e:
            check("walk depth 0 raises", "between 1 and 32" in str(e), str(e))
        try:
            fs.walk("/", max_depth=33)
            check("walk depth 33 raises", False)
        except (RuntimeError, OSError) as e:
            check("walk depth 33 raises", "between 1 and 32" in str(e), str(e))

        dual_path = os.path.join(IMG, "dual.img")
        if os.path.exists(dual_path):
            dual = q.open(dual_path)
            try:
                dual.filesystem()
                check("dual auto raises", False)
            except (RuntimeError, OSError) as e:
                check("dual auto raises", "multiple filesystems found" in str(e), str(e))
            f1 = dual.filesystem(partition=1)
            f2 = dual.filesystem(partition=2)
            check("dual partition 1", f1.kind_name == "fat32", f1.kind_name)
            check("dual partition 2", f2.kind_name == "ext4", f2.kind_name)
        else:
            print("  SKIP dual.img not built")

        code = "import qemu_fs as q; q.open(%r, writable=True)" % img_path
        proc = subprocess.run([sys.executable, "-c", code], capture_output=True, text=True)
        check("flock blocks second process", proc.returncode != 0, proc.stderr.strip())

        lock_img = os.path.join(td, "fcntl.img")
        shutil.copyfile(os.path.join(IMG, "ext4_inline.img"), lock_img)
        holder_code = (
            "import fcntl,sys\n"
            "f=open(%r,'r+b')\n"
            "fcntl.lockf(f,fcntl.LOCK_EX|fcntl.LOCK_NB)\n"
            "print('held',flush=True)\n"
            "sys.stdin.read()\n"
        ) % lock_img
        holder = subprocess.Popen([sys.executable, "-c", holder_code],
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                  text=True)
        try:
            holder.stdout.readline()
            try:
                q.open(lock_img, writable=True)
                check("fcntl lock detected", False, "open went through")
            except (RuntimeError, OSError) as e:
                msg = str(e)
                check("fcntl lock detected",
                      "holds a write lock" in msg and "QEMU/qemu-img" in msg, msg[:100])
        finally:
            holder.terminate()
            holder.wait(timeout=10)

        life_img = os.path.join(td, "life.img")
        shutil.copyfile(os.path.join(IMG, "ext4_inline.img"), life_img)
        im1 = q.open(life_img, writable=True)
        im2 = q.open(life_img, writable=True)
        del im1
        gc.collect()
        code = "import qemu_fs as q; q.open(%r, writable=True)" % life_img
        proc = subprocess.run([sys.executable, "-c", code], capture_output=True, text=True)
        check("lock survives first handle drop", proc.returncode != 0, proc.stderr.strip())
        del im2
        gc.collect()
        proc = subprocess.run([sys.executable, "-c", code], capture_output=True, text=True)
        check("lock released with last handle", proc.returncode == 0, proc.stderr.strip())

        qc = os.path.join(IMG, "qcow2_ext4.img")
        before = hashlib.sha256(open(qc, "rb").read()).hexdigest()
        rfs = q.open(qc).filesystem(replay=True)
        check("replay on read-only works on copy", rfs.kind_name == "ext4", rfs.kind_name)
        after = hashlib.sha256(open(qc, "rb").read()).hexdigest()
        check("replay copy leaves original", before == after)
        try:
            q.open(qc).filesystem(replay=True, replay_copy=False)
            check("replay copy opt-out refuses", False)
        except (RuntimeError, OSError) as e:
            check("replay copy opt-out refuses", "read-only" in str(e), str(e))

        bimg = os.path.join(td, "backup.img")
        shutil.copyfile(os.path.join(IMG, "ext4_inline.img"), bimg)
        pre_hash = hashlib.sha256(open(bimg, "rb").read()).hexdigest()
        bi = q.open(bimg, writable=True, backup=True)
        check("backup is deferred until first write", not os.path.exists(bimg + ".bak"))
        bi.filesystem().create("/under_backup.txt", b"data")
        check("backup created on first write", os.path.exists(bimg + ".bak"))
        check("backup keeps pre-write bytes",
              hashlib.sha256(open(bimg + ".bak", "rb").read()).hexdigest() == pre_hash)

        qbimg = os.path.join(td, "backup_qcow2.img")
        shutil.copyfile(os.path.join(IMG, "qcow2_ext4.img"), qbimg)
        qpre = hashlib.sha256(open(qbimg, "rb").read()).hexdigest()
        qi = q.open(qbimg, writable=True, backup=True)
        check("qcow2 backup deferred", not os.path.exists(qbimg + ".bak"))
        qi.filesystem().create("/qcow2_backup.txt", b"data")
        check("qcow2 backup created", os.path.exists(qbimg + ".bak"))
        check("qcow2 backup keeps pre-write bytes",
              hashlib.sha256(open(qbimg + ".bak", "rb").read()).hexdigest() == qpre)
    finally:
        shutil.rmtree(td, ignore_errors=True)


def t_android_sparse():
    """Android sparse wrapper: RAW/FILL/DONT_CARE/CRC32 chunks, sparse-wrapped
    EROFS, writable rejection, and malformed header/chunk validation."""
    print("android sparse")
    path = os.path.join(IMG, "android_sparse.img")
    rawp = os.path.join(IMG, "android_sparse.raw")
    if not (os.path.exists(path) and os.path.exists(rawp)):
        print("  SKIP android sparse fixtures missing (run tests/make_android.py)")
        return
    raw = open(rawp, "rb").read()
    img = q.open(path)
    check("sparse format detected", img.format == "android_sparse", img.format)
    check("sparse probe first", q.probe(path)[0]["format"] == "android_sparse", str(q.probe(path)[:1]))
    check("sparse virtual size", img.size == len(raw) == 49152, str(img.size))
    check("sparse full decode", img.read(0, img.size) == raw)
    check("sparse cross-chunk read", img.read(4000, 2500) == raw[4000:6500])
    check("sparse fill pattern", img.read(8192, 16) == b"\xde\xad\xbe\xef" * 4,
          repr(img.read(8192, 16)))
    check("sparse dont-care zeros", img.read(16384, 64) == b"\0" * 64)
    check("sparse past-eof padding",
          img.read(img.size - 4, 16, allow_past_eof=True) == raw[-4:] + b"\0" * 12)
    try:
        img.read(img.size - 4, 16)
        check("sparse past-eof rejected", False)
    except Exception as e:
        check("sparse past-eof rejected", "past the image size" in str(e), str(e))
    details = img.info()["details"]
    check("sparse info chunk counts",
          details.get("raw_chunks") == "3" and details.get("fill_chunks") == "2" and
          details.get("dont_care_chunks") == "2" and details.get("crc32_chunks") == "0" and
          details.get("block_size") == "4096" and details.get("total_blocks") == "12",
          str(details))
    try:
        q.open(path, writable=True)
        check("sparse writable rejected", False)
    except Exception as e:
        check("sparse writable rejected",
              "android_sparse" in str(e) and "writable" in str(e), str(e))
    crc_path = os.path.join(IMG, "android_sparse_crc.img")
    crc_raw = open(os.path.join(IMG, "android_sparse_crc.raw"), "rb").read()
    ci = q.open(crc_path)
    check("sparse crc chunk accepted", ci.format == "android_sparse" and ci.size == 12288,
          f"{ci.format} {ci.size}")
    check("sparse crc chunk data", ci.read(0, ci.size) == crc_raw)
    check("sparse crc chunk count", ci.info()["details"].get("crc32_chunks") == "1",
          str(ci.info()["details"]))
    fs = q.open(os.path.join(IMG, "erofs_sparse.img")).filesystem()
    check("sparse erofs detected", fs.kind_name == "erofs", fs.kind_name)
    check("sparse erofs read hello", fs.read_file("/hello.txt") == b"hello erofs\n")
    check("sparse erofs read nested", len(fs.read_file("/dir/nested.txt")) == 5000)
    check("sparse erofs read big", len(fs.read_file("/big.bin")) == 9000)
    check("non-super has no super partitions",
          q.open(path).super_partitions() == [])

    td = tempfile.mkdtemp(prefix="qfs_sparse_bad_")
    try:
        def bad(name, data, needle):
            fp = os.path.join(td, name)
            with open(fp, "wb") as f:
                f.write(data)
            try:
                q.open(fp)
                check(f"sparse malformed {name}", False, "no error raised")
            except Exception as e:
                check(f"sparse malformed {name}", needle in str(e), str(e)[:140])

        good = bytearray(open(path, "rb").read())

        def mut(off, data):
            b = bytearray(good)
            b[off:off + len(data)] = data
            return bytes(b)

        bad("short_hdr", good[:20], "truncated file header")
        bad("bad_major", mut(4, struct.pack("<H", 2)), "unsupported version")
        bad("bad_hdrsz", mut(8, struct.pack("<H", 20)), "invalid header sizes")
        bad("bad_blksz0", mut(12, struct.pack("<I", 0)), "invalid block size")
        bad("bad_blksz_align", mut(12, struct.pack("<I", 4095)), "invalid block size")
        bad("too_many_chunks", mut(20, struct.pack("<I", 4000001)), "too many chunks")
        bad("unknown_chunk", mut(28, struct.pack("<H", 0x1234)), "unknown chunk type")
        bad("raw_data_short", mut(28 + 8, struct.pack("<I", 0x7fffffff)), "truncated chunk data")
        bad("raw_decl_short", mut(28 + 4, struct.pack("<I", 2)), "raw chunk data")
        bad("output_exceeds", mut(16, struct.pack("<I", 0)), "raw chunk exceeds total_blks")
        bad("output_short", mut(16, struct.pack("<I", 13)), "chunks expand")

        def hdr(total_blks, total_chunks, blk=4096):
            return struct.pack("<IHHHHIIII", 0xED26FF3A, 1, 0, 28, 12, blk,
                               total_blks, total_chunks, 0)

        bad("fill_no_pattern", hdr(1, 1) + struct.pack("<HHII", 0xCAC2, 0, 1, 12),
            "fill chunk missing pattern")
        bad("crc_no_data", hdr(0, 1) + struct.pack("<HHII", 0xCAC4, 0, 0, 12),
            "crc32 chunk missing")
        bad("raw_extra_payload", hdr(1, 1) +
            struct.pack("<HHII", 0xCAC1, 0, 1, 12 + 4096 + 4) + b"A" * 4096 + b"junk",
            "raw chunk data")
        bad("fill_extra_payload", hdr(1, 1) +
            struct.pack("<HHII", 0xCAC2, 0, 1, 20) + b"\xde\xad\xbe\xef" + b"junk",
            "fill chunk payload must be 4")
        bad("dontcare_payload", hdr(1, 1) +
            struct.pack("<HHII", 0xCAC3, 0, 1, 16) + b"junk",
            "dont-care chunk has unexpected payload")
        bad("crc_extra_payload", hdr(0, 1) +
            struct.pack("<HHII", 0xCAC4, 0, 0, 20) + b"\0" * 8,
            "crc32 chunk payload must be 4")
        bad("chunk_hdr_small", hdr(1, 1) + struct.pack("<HHII", 0xCAC3, 0, 1, 8),
            "smaller than header")
        bad("truncated_chunks", hdr(1, 2) + struct.pack("<HHII", 0xCAC3, 0, 1, 12),
            "truncated chunk header")
    finally:
        shutil.rmtree(td, ignore_errors=True)


def t_android_super():
    """Android super LP metadata: geometry/backup, metadata slots, slot
    suffixes, split + zero extents, sparse-wrapped super, malformed inputs,
    Python API, CLI and qfs_http integration."""
    print("android super")
    sys.path.insert(0, HERE) if HERE not in sys.path else None
    import make_android as ma

    def pat(n, seed=0):
        return bytes(((i * 37 + seed * 53 + (i >> 3) * 11) & 0xFF) for i in range(n))

    super_path = os.path.join(IMG, "super.img")
    sp_path = os.path.join(IMG, "super_sparse.img")
    if not (os.path.exists(super_path) and os.path.exists(sp_path)):
        print("  SKIP android super fixtures missing (run tests/make_android.py)")
        return
    orig = open(super_path, "rb").read()
    erofs = open(os.path.join(IMG, "erofs.img"), "rb").read()
    v1 = (b"VENDOR-A-EXTENT-1|" * 6000)[:20 * 512]
    v2 = pat(8 * 512, seed=7)
    s1 = (b"SLOT-B-SLOTP!|" * 300)[:4 * 512]

    for label, fn in (("raw", super_path), ("sparse", sp_path)):
        img = q.open(fn)
        if label == "sparse":
            check("super sparse wrapper format", img.format == "android_sparse" and img.size == 2097152,
                  f"{img.format} {img.size}")
        check(f"super {label} raw bytes", img.read(0, img.size) == orig)
        sps = img.super_partitions()
        check(f"super {label} lists two partitions", [p.name for p in sps] == ["system_a", "vendor_a"],
              str([p.name for p in sps]))
        sysp, vend = sps
        check(f"super {label} system attrs",
              sysp.group == "default" and sysp.slot == 0 and sysp.attributes == 1 and
              sysp.readonly and not sysp.disabled and sysp.available and sysp.reason is None and
              sysp.size == 65536,
              str(sysp.info()))
        sinfo = sysp.open().info()
        check(f"super {label} system open info",
              sinfo["format"] == "android_super" and sinfo["size"] == 65536 and
              sinfo["details"].get("partition") == "system_a" and
              sinfo["details"].get("group") == "default" and
              sinfo["details"].get("slot") == "0" and
              sinfo["details"].get("logical_block_size") == "4096" and
              "linear:0+128@2048" in sinfo["details"].get("extents", ""),
              str(sinfo))
        sfs = sysp.filesystem()
        check(f"super {label} system erofs", sfs.kind_name == "erofs" and
              sfs.read_file("/hello.txt") == b"hello erofs\n")
        check(f"super {label} system nested", len(sfs.read_file("/dir/nested.txt")) == 5000)
        check(f"super {label} system big", len(sfs.read_file("/big.bin")) == 9000)
        check(f"super {label} vendor meta",
              vend.group == "qti_dynamic_partitions_a" and vend.size == 16384 and
              vend.available and not vend.readonly,
              str(vend.info()))
        vd = vend.open()
        check(f"super {label} vendor extent 1", vd.read(0, 20 * 512) == v1)
        check(f"super {label} vendor extent 2", vd.read(20 * 512, 8 * 512) == v2)
        check(f"super {label} vendor boundary cross",
              vd.read(20 * 512 - 16, 32) == v1[-16:] + v2[:16])
        check(f"super {label} vendor zero extent",
              vd.read(28 * 512, 4 * 512) == b"\0" * (4 * 512))
        check(f"super {label} vendor past-eof zero",
              vd.read(16384 - 8, 32, allow_past_eof=True) ==
              b"\0" * 8 + b"\0" * 24)
        try:
            vend.filesystem()
            check(f"super {label} vendor no fs rejected", False)
        except Exception as e:
            check(f"super {label} vendor no fs rejected",
                  "no supported filesystem" in str(e), str(e)[:100])
        slot1 = img.super_partitions(slot=1)
        check(f"super {label} slot1 suffix",
              len(slot1) == 1 and slot1[0].name == "slotp_b" and
              slot1[0].group == "slotgrp_b" and slot1[0].slot == 1 and
              slot1[0].attributes == 1 and slot1[0].readonly and slot1[0].size == 2048,
              str([(p.name, p.group, p.attributes, p.size) for p in slot1]))
        check(f"super {label} slot1 data", slot1[0].open().read(0, 2048) == s1)
        try:
            img.super_partitions(slot=2)
            check(f"super {label} bad slot rejected", False)
        except Exception as e:
            check(f"super {label} bad slot rejected", "out of range" in str(e), str(e)[:100])
        afs = img.filesystem()
        check(f"super {label} auto single fs", afs.kind_name == "erofs" and
              afs.read_file("/hello.txt") == b"hello erofs\n")
        efs = img.filesystem(super_partition="system_a")
        check(f"super {label} explicit fs", efs.read_file("/hello.txt") == b"hello erofs\n")
        efs0 = img.filesystem(super_slot=0)
        check(f"super {label} slot-only fs auto", efs0.kind_name == "erofs" and
              efs0.read_file("/hello.txt") == b"hello erofs\n")
        try:
            img.filesystem(super_slot=1)
            check(f"super {label} slot-only no fs rejected", False)
        except Exception as e:
            check(f"super {label} slot-only no fs rejected",
                  "no supported filesystem" in str(e) and "slot 1" in str(e) and
                  "Some(" not in str(e) and "slotp_b" in str(e), str(e)[:160])
        for kw in ({"replay": True}, {"force": True}):
            try:
                img.filesystem(**kw)
                check(f"super {label} auto {list(kw)[0]} rejected", False)
            except Exception as e:
                check(f"super {label} auto {list(kw)[0]} rejected",
                      "journal replay/force is not supported on Android super logical partitions" in str(e),
                      str(e)[:140])
        try:
            img.filesystem(replay=True, replay_copy=False)
            check(f"super {label} auto replay no-copy rejected", False)
        except Exception as e:
            check(f"super {label} auto replay no-copy rejected",
                  "journal replay/force is not supported on Android super logical partitions" in str(e),
                  str(e)[:140])
        try:
            img.filesystem(super_partition="missing")
            check(f"super {label} missing partition error", False)
        except Exception as e:
            check(f"super {label} missing partition error",
                  "not found" in str(e) and "system_a" in str(e) and "vendor_a" in str(e), str(e)[:120])
        try:
            img.filesystem(partition=1, super_partition="system_a")
            check(f"super {label} partition conflict", False)
        except Exception as e:
            check(f"super {label} partition conflict", "cannot be combined" in str(e), str(e)[:120])
        try:
            img.filesystem(partition=1, super_slot=0)
            check(f"super {label} slot conflict", False)
        except Exception as e:
            check(f"super {label} slot conflict", "cannot be combined" in str(e), str(e)[:120])
        try:
            img.filesystem(super_partition="slotp_b", super_slot=1)
            check(f"super {label} slot1 no fs rejected", False)
        except Exception as e:
            check(f"super {label} slot1 no fs rejected",
                  "no supported filesystem" in str(e), str(e)[:100])

    wimg = q.open(super_path, writable=True)
    for kw in ({"replay": True}, {"force": True}):
        try:
            wimg.filesystem(**kw)
            check(f"super writable auto {list(kw)[0]} rejected", False)
        except Exception as e:
            check(f"super writable auto {list(kw)[0]} rejected",
                  "journal replay/force is not supported on Android super logical partitions" in str(e),
                  str(e)[:140])
        try:
            wimg.filesystem(super_partition="system_a", **kw)
            check(f"super writable explicit {list(kw)[0]} rejected", False)
        except Exception as e:
            check(f"super writable explicit {list(kw)[0]} rejected",
                  "journal replay/force is not supported on Android super logical partitions" in str(e),
                  str(e)[:140])
    del wimg

    td = tempfile.mkdtemp(prefix="qfs_super_bad_")
    try:
        def variant(name, mutate):
            b = bytearray(orig)
            mutate(b)
            fp = os.path.join(td, name)
            with open(fp, "wb") as f:
                f.write(b)
            return fp

        def patch_geom(b, max_size=None, slots=None, lbs=None, struct_size=None):
            for off in (4096, 8192):
                g = bytearray(b[off:off + 52])
                if struct_size is not None:
                    struct.pack_into("<I", g, 4, struct_size)
                if max_size is not None:
                    struct.pack_into("<I", g, 40, max_size)
                if slots is not None:
                    struct.pack_into("<I", g, 44, slots)
                if lbs is not None:
                    struct.pack_into("<I", g, 48, lbs)
                g[8:40] = b"\0" * 32
                g[8:40] = hashlib.sha256(bytes(g)).digest()
                b[off:off + 52] = g

        # Primary geometry checksum damage falls back to backup geometry.
        p = variant("geom_primary_bad.img",
                    lambda b: b.__setitem__(4096 + 48, b[4096 + 48] ^ 1))
        check("super backup geometry fallback",
              [x.name for x in q.open(p).super_partitions()] == ["system_a", "vendor_a"])
        # Both geometry copies corrupt -> clear error.
        def both_geom_checksum(b):
            b[4096 + 48] ^= 1
            b[8192 + 48] ^= 1
        p = variant("geom_both_bad.img", both_geom_checksum)
        try:
            q.open(p).super_partitions()
            check("super both geometry checksum rejected", False)
        except Exception as e:
            check("super both geometry checksum rejected",
                  "invalid geometry" in str(e) and "checksum" in str(e), str(e)[:120])
        # Both geometry magic gone -> not a super image.
        def both_geom_magic(b):
            b[4096] ^= 1
            b[8192] ^= 1
        p = variant("geom_no_magic.img", both_geom_magic)
        check("super absent geometry empty", q.open(p).super_partitions() == [])
        # Geometry field validation with correct checksums.
        for nm, kw, needle in (
            ("max_nonaligned", dict(max_size=4097), "metadata_max_size"),
            ("slots0", dict(slots=0), "metadata_slot_count"),
            ("slots_huge", dict(slots=101), "metadata_slot_count"),
            ("lbs0", dict(lbs=0), "logical_block_size"),
            ("struct_bad", dict(struct_size=99), "geometry struct size"),
        ):
            p = variant(f"geom_{nm}.img", lambda b, kw=kw: patch_geom(b, **kw))
            try:
                q.open(p).super_partitions()
                check(f"super geometry invalid {nm}", False)
            except Exception as e:
                check(f"super geometry invalid {nm}",
                      "invalid geometry" in str(e) and needle in str(e), str(e)[:140])
        # Primary metadata damaged -> backup slot 0 works.
        p = variant("meta_primary_bad.img", lambda b: b.__setitem__(12288, b[12288] ^ 0xff))
        check("super backup metadata fallback",
              [x.name for x in q.open(p).super_partitions(slot=0)] == ["system_a", "vendor_a"])
        # Both slot 0 metadata copies damaged -> default falls back to slot 1;
        # explicit slot 0 fails.
        def slot0_both_bad(b):
            b[12288] ^= 0xff
            b[20480] ^= 0xff
        p = variant("slot0_both_bad.img", slot0_both_bad)
        check("super default falls back to slot1",
              [x.name for x in q.open(p).super_partitions()] == ["slotp_b"])
        try:
            q.open(p).super_partitions(slot=0)
            check("super explicit bad slot0 rejected", False)
        except Exception as e:
            check("super explicit bad slot0 rejected",
                  "invalid metadata" in str(e) and "slot 0" in str(e), str(e)[:120])
        # Table checksum damage in both slot-0 copies.
        def slot0_tables_bad(b):
            b[12288 + 256] ^= 0x55
            b[20480 + 256] ^= 0x55
        p = variant("slot0_tables_bad.img", slot0_tables_bad)
        try:
            q.open(p).super_partitions(slot=0)
            check("super table checksum rejected", False)
        except Exception as e:
            check("super table checksum rejected",
                  "tables checksum mismatch" in str(e), str(e)[:120])
        # Header version too new (primary and backup slot 0).
        def slot0_ver_bad(b):
            b[12288 + 4] = 11
            b[20480 + 4] = 11
        p = variant("slot0_ver_bad.img", slot0_ver_bad)
        try:
            q.open(p).super_partitions(slot=0)
            check("super header version rejected", False)
        except Exception as e:
            check("super header version rejected",
                  "unsupported metadata version 11.2" in str(e), str(e)[:140])

        # Replace both metadata copies for a slot with a generated blob.
        def with_meta(name, blob, slot=0):
            b = bytearray(orig)
            assert len(blob) <= 4096
            primary = 12288 + slot * 4096
            backup = 12288 + 2 * 4096 + slot * 4096
            for off in (primary, backup):
                b[off:off + 4096] = blob + b"\0" * (4096 - len(blob))
            fp = os.path.join(td, name)
            with open(fp, "wb") as f:
                f.write(b)
            return fp

        def four_slots(name, blobs):
            b = bytearray(orig)
            for off in (4096, 8192):
                g = bytearray(b[off:off + 52])
                struct.pack_into("<I", g, 44, 4)
                g[8:40] = b"\0" * 32
                g[8:40] = hashlib.sha256(bytes(g)).digest()
                b[off:off + 52] = g
            base = 12288
            b[base:base + 4 * 4096 * 2] = b"\0" * (4 * 4096 * 2)
            for slot, blob in blobs.items():
                assert len(blob) <= 4096
                for off in (base + slot * 4096, base + 4 * 4096 + slot * 4096):
                    b[off:off + 4096] = blob + b"\0" * (4096 - len(blob))
            fp = os.path.join(td, name)
            with open(fp, "wb") as f:
                f.write(b)
            return fp

        bdev = (2048, 4096, 0, 2097152, "super", 0)
        # Metadata slots above 1 work when no partition/group/device asks for
        # a slot suffix; slot=None skips slots whose suffix flags are invalid.
        blob2 = ma.metadata_blob(
            [("slot2p", 1, 0, 1, 0)], [(128, 0, 2048, 0)],
            [("g2", 0, 0)], [bdev], minor=2)
        p4 = four_slots("four_slots.img", {2: blob2})
        ps4 = q.open(p4).super_partitions(slot=2)
        check("super slot2 unsuffixed accepted",
              len(ps4) == 1 and ps4[0].name == "slot2p" and ps4[0].slot == 2 and
              ps4[0].size == 65536 and ps4[0].open().read(0, 16) == erofs[:16],
              str([(p.name, p.slot, p.size) for p in ps4]))
        check("super slot2 auto selects slot2",
              q.open(p4).filesystem().read_file("/hello.txt") == b"hello erofs\n")
        bad_suf = ma.metadata_blob(
            [("p", 2, 0, 1, 0)], [(128, 0, 2048, 0)],
            [("g", 0, 0)], [bdev], minor=2)
        blob3 = ma.metadata_blob(
            [("slot3p", 1, 0, 1, 0)], [(128, 0, 2048, 0)],
            [("g3", 0, 0)], [bdev], minor=2)
        p4b = four_slots("four_slots_skip.img", {2: bad_suf, 3: blob3})
        ps4b = q.open(p4b).super_partitions()
        check("super slot3 selected after invalid slot2 suffix",
              len(ps4b) == 1 and ps4b[0].name == "slot3p" and ps4b[0].slot == 3,
              str([(p.name, p.slot) for p in ps4b]))
        try:
            q.open(p4b).super_partitions(slot=2)
            check("super slot2 suffix flag rejected", False)
        except Exception as e:
            check("super slot2 suffix flag rejected",
                  "only defined for slot 0/1" in str(e), str(e)[:140])
        # v10.0 header (128 bytes) and linear mapping.
        blob = ma.metadata_blob(
            [("p0", 0, 0, 1, 0)], [(8, 0, 2048, 0)],
            [("g0", 0, 0)], [bdev], minor=0)
        p = with_meta("minor0.img", blob, 0)
        ps = q.open(p).super_partitions(slot=0)
        check("super v10.0 header accepted",
              len(ps) == 1 and ps[0].name == "p0" and ps[0].size == 4096 and
              ps[0].open().read(0, 16) == erofs[:16],
              str([(x.name, x.size) for x in ps]))
        # v10.1 DISABLED attribute is valid; partition is unavailable/readable error.
        blob = ma.metadata_blob(
            [("p1", 8, 0, 1, 0)], [(8, 0, 2048, 0)],
            [("g1", 0, 0)], [bdev], minor=1)
        p = with_meta("minor1_disabled.img", blob, 0)
        ps = q.open(p).super_partitions(slot=0)
        check("super v10.1 disabled attr",
              len(ps) == 1 and ps[0].disabled and not ps[0].available and
              not ps[0].readonly and ps[0].size == 4096 and
              "disabled" in (ps[0].reason or ""), str(ps[0].info()))
        try:
            ps[0].open()
            check("super disabled open rejected", False)
        except Exception as e:
            check("super disabled open rejected", "disabled" in str(e), str(e)[:100])
        # DISABLED is not a valid v10.0 attribute.
        blob = ma.metadata_blob(
            [("p1", 8, 0, 1, 0)], [(8, 0, 2048, 0)],
            [("g1", 0, 0)], [bdev], minor=0)
        p = with_meta("minor0_badattr.img", blob, 0)
        try:
            q.open(p).super_partitions(slot=0)
            check("super v10.0 unknown attr rejected", False)
        except Exception as e:
            check("super v10.0 unknown attr rejected",
                  "invalid attributes" in str(e), str(e)[:120])
        # Unknown attribute bit in v10.2.
        blob = ma.metadata_blob(
            [("p1", 0x100, 0, 1, 0)], [(8, 0, 2048, 0)],
            [("g1", 0, 0)], [bdev], minor=2)
        p = with_meta("bad_attr_bit.img", blob, 0)
        try:
            q.open(p).super_partitions(slot=0)
            check("super unknown attr bit rejected", False)
        except Exception as e:
            check("super unknown attr bit rejected",
                  "invalid attributes" in str(e), str(e)[:120])
        # Structural metadata validation.
        for nm, args, needle in (
            ("extent_list", dict(
                partitions=[("bad", 0, 0, 2, 0)], extents=[(8, 0, 2048, 0)],
                groups=[("g", 0, 0)], bdevs=[bdev]), "extent list"),
            ("group_idx", dict(
                partitions=[("bad", 0, 0, 1, 3)], extents=[(8, 0, 2048, 0)],
                groups=[("g", 0, 0)], bdevs=[bdev]), "group index"),
            ("no_bdev", dict(
                partitions=[("p", 0, 0, 1, 0)], extents=[(8, 0, 2048, 0)],
                groups=[("g", 0, 0)], bdevs=[]), "does not specify a super block device"),
            ("bad_source", dict(
                partitions=[("p", 0, 0, 1, 0)], extents=[(8, 0, 2048, 1)],
                groups=[("g", 0, 0)], bdevs=[bdev]), "references missing block device"),
            ("overlap", dict(
                partitions=[("p", 0, 0, 1, 0)], extents=[(8, 0, 2048, 0)],
                groups=[("g", 0, 0)], bdevs=[(0, 4096, 0, 2097152, "super", 0)]),
             "overlaps logical partition contents"),
        ):
            blob = ma.metadata_blob(args["partitions"], args["extents"],
                                    args["groups"], args["bdevs"], minor=2)
            p = with_meta(f"meta_{nm}.img", blob, 0)
            try:
                q.open(p).super_partitions(slot=0)
                check(f"super structural {nm} rejected", False)
            except Exception as e:
                check(f"super structural {nm} rejected",
                      needle in str(e), str(e)[:140])
        # Bad target type / extent beyond image are per-partition unavailable,
        # not parse failures.
        blob = ma.metadata_blob(
            [("u", 0, 0, 1, 0)], [(8, 2, 2048, 0)],
            [("g", 0, 0)], [bdev], minor=2)
        p = with_meta("unknown_target.img", blob, 0)
        ps = q.open(p).super_partitions(slot=0)
        check("super unknown target type unavailable",
              len(ps) == 1 and not ps[0].available and
              "unknown target type 2" in (ps[0].reason or ""), str(ps[0].info()))
        blob = ma.metadata_blob(
            [("o", 0, 0, 1, 0)], [(8192, 0, 4096, 0)],
            [("g", 0, 0)], [bdev], minor=2)
        p = with_meta("extent_oob.img", blob, 0)
        ps = q.open(p).super_partitions(slot=0)
        check("super extent beyond image unavailable",
              len(ps) == 1 and not ps[0].available and
              "exceeds image size" in (ps[0].reason or ""), str(ps[0].info()))
        # Slot-suffixed name overflow.
        blob = ma.metadata_blob(
            [("x" * 35, 2, 0, 1, 0)], [(8, 0, 2048, 0)],
            [("g", 0, 0)], [bdev], minor=2)
        p = with_meta("long_suffix.img", blob, 0)
        try:
            q.open(p).super_partitions(slot=0)
            check("super slot suffix name overflow rejected", False)
        except Exception as e:
            check("super slot suffix name overflow rejected",
                  "too long for slot suffix" in str(e), str(e)[:140])

        # Two real filesystems in super: auto fs and qfs_http must list choices.
        blob = ma.metadata_blob(
            [("system_a", 1, 0, 1, 0), ("system_b", 1, 1, 1, 0)],
            [(128, 0, 2048, 0), (128, 0, 2048, 0)],
            [("default", 0, 0)], [bdev], minor=2)
        p_multi = with_meta("multi_fs.img", blob, 0)
        mi = q.open(p_multi)
        try:
            mi.filesystem()
            check("super multiple fs rejected", False)
        except Exception as e:
            msg = str(e)
            check("super multiple fs rejected",
                  "multiple filesystems found" in msg and "system_a: erofs" in msg and
                  "system_b: erofs" in msg and "super_partition" in msg, msg[:160])
        check("super explicit second fs", mi.filesystem(super_partition="system_b")
              .read_file("/hello.txt") == b"hello erofs\n")
        try:
            mi.filesystem(super_slot=0)
            check("super slot multiple fs rejected", False)
        except Exception as e:
            msg = str(e)
            check("super slot multiple fs rejected",
                  "multiple filesystems found in Android super metadata slot 0" in msg and
                  "Some(" not in msg and "super_partition" in msg, msg[:180])

        # CLI superls / --super-partition / --super-slot, including JSON.
        rc = _run
        c, out = rc([sys.executable, "-m", "qemu_fs_cli", "superls", super_path], rc=True)
        check("cli superls lists", c == 0 and "system_a" in out and "vendor_a" in out and
              "fs=erofs" in out and "qti_dynamic_partitions_a" in out, out.strip()[:180])
        c, out = rc([sys.executable, "-m", "qemu_fs_cli", "superls", "--json", super_path], rc=True)
        try:
            j = __import__("json").loads(out)
            ok = (len(j) == 2 and j[0]["name"] == "system_a" and j[0]["filesystem"] == "erofs" and
                  j[1]["name"] == "vendor_a" and j[1]["filesystem"] is None and
                  j[0]["available"] is True)
        except Exception:
            ok = False
        check("cli superls --json", c == 0 and ok, out.strip()[:180])
        c, out = rc([sys.executable, "-m", "qemu_fs_cli", "superls", super_path,
                     "--super-slot", "1"], rc=True)
        check("cli superls slot 1", c == 0 and "slotp_b" in out and "slotgrp_b" in out,
              out.strip()[:140])
        c, out = rc([sys.executable, "-m", "qemu_fs_cli", "superls", super_path,
                     "--super-partition", "system_a"], rc=True)
        check("cli superls rejects --super-partition",
              c != 0 and "cannot be used with superls" in out, out.strip()[:140])
        c, out = rc([sys.executable, "-m", "qemu_fs_cli", "--super-partition", "system_a",
                     "ls", super_path, "/"], rc=True)
        check("cli --super-partition before subcommand",
              c == 0 and "hello.txt" in out, out.strip()[:140])
        c, out = rc([sys.executable, "-m", "qemu_fs_cli", "cat",
                     sp_path + ":/hello.txt", "--super-slot", "0"], rc=True)
        check("cli --super-slot alone auto fs",
              c == 0 and out == "hello erofs\n", repr(out[:80]))
        for bad_slot in ("abc", "-1", "4294967296"):
            c, out = rc([sys.executable, "-m", "qemu_fs_cli", "superls", super_path,
                         "--super-slot", bad_slot], rc=True)
            check(f"cli invalid --super-slot {bad_slot} rejected",
                  c == 2 and "invalid --super-slot value" in out, out.strip()[:160])
        c, out = rc([sys.executable, "-m", "qemu_fs_cli", "ls", super_path, "/",
                     "--super-partition", "system_a"], rc=True)
        check("cli --super-partition ls", c == 0 and "hello.txt" in out and "big.bin" in out,
              out.strip()[:140])
        c, out = rc([sys.executable, "-m", "qemu_fs_cli", "cat",
                     super_path + ":/hello.txt", "--super-partition", "system_a"], rc=True)
        check("cli --super-partition cat", c == 0 and out == "hello erofs\n", repr(out[:80]))
        c, out = rc([sys.executable, "-m", "qemu_fs_cli", "ls", sp_path, "/",
                     "--super-partition", "system_a"], rc=True)
        check("cli sparse super ls", c == 0 and "hello.txt" in out, out.strip()[:120])
        c, out = rc([sys.executable, "-m", "qemu_fs_cli", "ls", super_path, "/",
                     "--super-partition", "missing"], rc=True)
        check("cli --super-partition missing", c != 0 and "not found" in out, out.strip()[:120])
        c, out = rc([sys.executable, "-m", "qemu_fs_cli", "ls", super_path, "/",
                     "--partition", "1", "--super-partition", "system_a"], rc=True)
        check("cli super+partition conflict", c != 0 and "cannot be combined" in out,
              out.strip()[:120])
        # Rust CLI binary if built.
        binp = os.path.join(os.path.dirname(HERE), "target", "release", "qemu-fs")
        if os.path.exists(binp):
            c, out = rc([binp, "superls", super_path], rc=True)
            check("rust cli superls", c == 0 and "system_a" in out and "fs=erofs" in out,
                  out.strip()[:160])
            c, out = rc([binp, "cat", super_path + ":/hello.txt",
                         "--super-partition", "system_a"], rc=True)
            check("rust cli --super-partition cat", c == 0 and out == "hello erofs\n",
                  repr(out[:80]))
            c, out = rc([binp, "superls", sp_path, "--super-slot", "1"], rc=True)
            check("rust cli superls slot1", c == 0 and "slotp_b" in out, out.strip()[:120])
            c, out = rc([binp, "--super-partition", "system_a", "ls", super_path, "/"], rc=True)
            check("rust cli global --super-partition before command",
                  c == 0 and "hello.txt" in out, out.strip()[:140])
            c, out = rc([binp, "--super-slot", "1", "superls", super_path], rc=True)
            check("rust cli global --super-slot before command",
                  c == 0 and "slotp_b" in out, out.strip()[:120])
            c, out = rc([binp, "cat", super_path + ":/hello.txt", "--super-slot", "0"], rc=True)
            check("rust cli --super-slot alone auto fs",
                  c == 0 and out == "hello erofs\n", repr(out[:80]))
            for bad_args, needle in (
                (["superls", super_path, "--super-slot", "abc"], "invalid --super-slot value"),
                (["superls", super_path, "--super-slot", "-1"], "invalid --super-slot value"),
                (["superls", super_path, "--super-slot"], "--super-slot requires a value"),
                (["--super-slot", "abc", "superls", super_path], "invalid --super-slot value"),
                (["--super-slot"], "--super-slot requires a value"),
                (["superls", super_path, "--super-slot", "4294967296"], "invalid --super-slot value"),
            ):
                c, out = rc([binp] + bad_args, rc=True)
                check(f"rust cli bad slot {bad_args[-2:]} rejected",
                      c != 0 and needle in out, out.strip()[:140])
            c, out = rc([binp, "superls", super_path, "--super-partition", "system_a"], rc=True)
            check("rust cli superls rejects --super-partition",
                  c != 0 and "cannot be used with superls" in out, out.strip()[:140])
            c, out = rc([binp, "cat", super_path + ":/hello.txt", "--replay-journal"], rc=True)
            check("rust cli auto super replay rejected",
                  c != 0 and "not supported on Android super" in out, out.strip()[:140])
            c, out = rc([binp, "cat", super_path + ":/hello.txt", "--force"], rc=True)
            check("rust cli auto super force rejected",
                  c != 0 and "not supported on Android super" in out, out.strip()[:140])
            for flag in ("--replay-journal", "--force"):
                c, out = rc([binp, "cat", sp_path + ":/hello.txt", flag], rc=True)
                check(f"rust cli sparse super {flag} rejected",
                      c != 0 and "not supported on Android super" in out, out.strip()[:140])

        # qfs_http: multi-fs super without flag exits and lists candidates.
        http = os.path.join(os.path.dirname(HERE), "examples", "qfs_http.py")
        c, out = rc([sys.executable, http, p_multi, "--bind", "127.0.0.1", "--port", "1"],
                    rc=True)
        check("qfs_http lists super candidates",
              c == 2 and "--super-partition system_a" in out and
              "--super-partition system_b" in out, out.strip()[:220])
        # qfs_http: explicit --super-partition actually serves the file.
        import socket, time
        s = socket.socket()
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]
        s.close()
        proc = subprocess.Popen(
            [sys.executable, http, super_path, "--super-partition", "system_a",
             "--bind", "127.0.0.1", "--port", str(port)],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        )
        try:
            ready = False
            for _ in range(50):
                if proc.poll() is not None:
                    break
                try:
                    with socket.create_connection(("127.0.0.1", port), timeout=0.2):
                        ready = True
                        break
                except OSError:
                    time.sleep(0.1)
            if ready:
                with socket.create_connection(("127.0.0.1", port), timeout=3) as conn:
                    conn.sendall(b"GET /hello.txt HTTP/1.0\r\nHost: x\r\n\r\n")
                    resp = b""
                    while True:
                        chunk = conn.recv(4096)
                        if not chunk:
                            break
                        resp += chunk
                body = resp.split(b"\r\n\r\n", 1)[1] if b"\r\n\r\n" in resp else b""
                check("qfs_http serves super file", body == b"hello erofs\n",
                      repr(resp[:120]))
            else:
                check("qfs_http serves super file", False,
                      f"server not ready rc={proc.poll()}")
        finally:
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()
        # qfs_http with only --super-slot 0: auto-pick system_a in that slot.
        s = socket.socket()
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]
        s.close()
        proc = subprocess.Popen(
            [sys.executable, http, sp_path, "--super-slot", "0",
             "--bind", "127.0.0.1", "--port", str(port)],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        )
        try:
            ready = False
            for _ in range(50):
                if proc.poll() is not None:
                    break
                try:
                    with socket.create_connection(("127.0.0.1", port), timeout=0.2):
                        ready = True
                        break
                except OSError:
                    time.sleep(0.1)
            if ready:
                with socket.create_connection(("127.0.0.1", port), timeout=3) as conn:
                    conn.sendall(b"GET /hello.txt HTTP/1.0\r\nHost: x\r\n\r\n")
                    resp = b""
                    while True:
                        chunk = conn.recv(4096)
                        if not chunk:
                            break
                        resp += chunk
                body = resp.split(b"\r\n\r\n", 1)[1] if b"\r\n\r\n" in resp else b""
                check("qfs_http serves super slot-only", body == b"hello erofs\n",
                      repr(resp[:120]))
            else:
                err = proc.stderr.read() if proc.poll() is not None else ""
                check("qfs_http serves super slot-only", False,
                      f"server not ready rc={proc.poll()} {err[:120]}")
        finally:
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()
    finally:
        shutil.rmtree(td, ignore_errors=True)


def t_cli():
    """The shipped CLI must expose stat/rm/link/xattr/import-tree, accept both
    `image path` and `image:/path`, and keep its first-glance text consistent
    with the package metadata (vhdx included)."""
    print("cli")
    import contextlib
    import io
    import shutil as _sh
    import tempfile
    from qemu_fs_cli import cli as climod

    tmp = tempfile.mkdtemp(prefix="qfscli")
    img = os.path.join(tmp, "t.img")
    _sh.copyfile(os.path.join(IMG, "ext4.img"), img)

    def cli(*a):
        return _run([sys.executable, "-m", "qemu_fs_cli", *a], rc=True)

    code, out = cli("--help")
    flat = " ".join(out.split())  # argparse wraps the description
    check("cli help mentions vhdx", "vhdx" in flat, flat[:80])
    check("cli help mentions no FUSE", "no FUSE" in flat, flat[:120])
    check("cli help lists new commands",
          all(x in out for x in ("stat", "rm", "link", "setxattr", "import-tree",
                                 "lvs", "rename", "chmod", "truncate", "symlink", "readlink")))
    check("cli help mentions exfat and lvm", "exFAT" in flat and "LVM2" in flat, flat[:160])

    # both spellings of a target must behave the same, and asking for both is an error
    c1, a = cli("ls", f"{img}:/")
    c2, b = cli("ls", img, "/")
    check("cli ls image:/path == image path", c1 == 0 and a == b and a.strip() != "", a[:40])
    c, out = cli("ls", img, "/", "/etc")
    check("cli rejects both spellings", c != 0 and "not both" in out, out.strip()[:70])

    # stat / link / nlink
    c, out = cli("stat", f"{img}:/hello.txt")
    check("cli stat nlink 1", "nlink: 1" in out, out[:90])
    check("cli stat inode line", "inode: " in out, out[:90])
    c, out = cli("link", f"{img}:/hello.txt", "/hello2")
    check("cli link ok", c == 0, out.strip())
    c, out = cli("stat", f"{img}:/hello2")
    check("cli stat nlink 2", "nlink: 2" in out, out[:90])
    fs = q.open(img).filesystem()
    check("cli link shares inode", fs.stat("/hello.txt").inode == fs.stat("/hello2").inode)

    # rm
    c, out = cli("rm", f"{img}:/hello2")
    check("cli rm ok", c == 0 and not q.open(img).filesystem().exists("/hello2"), out.strip())
    c, out = cli("rm", "images/sq_gzip.img:/hello.txt".replace("images/", IMG + "/"))
    check("cli rm on read-only fs errors", c != 0 and "read-only" in out, out.strip()[:70])

    # xattr round trip through the CLI
    c, out = cli("setxattr", f"{img}:/hello.txt", "security.selinux",
                 "u:object_r:system_file:s0", "--nul")
    check("cli setxattr ok", c == 0, out.strip())
    fs = q.open(img).filesystem()
    check("cli setxattr wrote NUL",
          fs.getxattr("/hello.txt", "security.selinux") == b"u:object_r:system_file:s0\x00")
    c, out = cli("xattr", f"{img}:/hello.txt")
    check("cli xattr lists value", "security.selinux" in out and "system_file" in out, out.strip())
    c, out = cli("getxattr", f"{img}:/hello.txt", "security.selinux")
    check("cli getxattr raw", c == 0 and out.startswith("u:object_r:system_file:s0"), out[:40])
    c, out = cli("rmxattr", f"{img}:/hello.txt", "security.selinux")
    check("cli rmxattr ok",
          c == 0 and q.open(img).filesystem().listxattr("/hello.txt") == [], out.strip())
    check("cli xattr round trip keeps other files",
          q.open(img).filesystem().read_file("/hello.txt").startswith(b"Hello"))

    # import-tree into a subdirectory
    host = os.path.join(tmp, "root")
    os.makedirs(os.path.join(host, "bin"))
    with open(os.path.join(host, "bin", "sh"), "wb") as f:
        f.write(b"#!/bin/sh\n")
    os.chmod(os.path.join(host, "bin", "sh"), 0o755)
    c, out = cli("mkdir", f"{img}:/system")
    check("cli mkdir ok", c == 0, out.strip())
    c, out = cli("import-tree", f"{img}:/system", host)
    check("cli import-tree ok", c == 0 and "imported 1" in out, out.strip())
    e = q.open(img).filesystem().stat("/system/bin/sh")
    check("cli import-tree mode", e.mode & 0o7777 == 0o755, oct(e.mode))
    c, out = cli("import-tree", f"{img}:/nope", host)
    check("cli import-tree creates missing dest", c == 0 and "imported 1" in out, out.strip()[:80])
    check("cli import-tree auto-created path",
          q.open(img).filesystem().read_file("/nope/bin/sh") == b"#!/bin/sh\n")

    # rename / chmod / truncate / symlink / readlink
    c, out = cli("symlink", f"{img}:/symtest", "hello.txt")
    check("cli symlink ok", c == 0 and q.open(img).filesystem().stat("/symtest").is_symlink, out.strip())
    c, out = cli("readlink", f"{img}:/symtest")
    check("cli readlink ok", c == 0 and out.strip() == "hello.txt", out.strip())
    c, out = cli("rename", f"{img}:/symtest", "/symtest2")
    check("cli rename ok", c == 0 and not q.open(img).filesystem().exists("/symtest") and
          q.open(img).filesystem().stat("/symtest2").is_symlink, out.strip())
    wfs = q.open(img, writable=True).filesystem()
    wfs.create("/trunc.txt", b"abcdefghij")
    del wfs
    gc.collect()
    c, out = cli("truncate", f"{img}:/trunc.txt", "4")
    check("cli truncate ok", c == 0 and q.open(img).filesystem().read_file("/trunc.txt") == b"abcd", out.strip())
    c, out = cli("chmod", f"{img}:/trunc.txt", "600")
    check("cli chmod ok", c == 0 and q.open(img).filesystem().stat("/trunc.txt").mode & 0o7777 == 0o600,
          out.strip())

    # LVM2 scan and --lv selection
    lvmfs = os.path.join(tmp, "lvmfs.img")
    _build_lvm_fs(lvmfs)
    c, out = cli("lvs", lvmfs)
    check("cli lvs lists LV", c == 0 and "vgfs/root" in out and "ok" in out, out.strip()[:100])
    c, out = cli("lvs", "--json", lvmfs)
    try:
        jv = __import__("json").loads(out)
        ok_lvs = len(jv) == 1 and jv[0]["vg"] == "vgfs" and jv[0]["name"] == "root" and jv[0]["available"] is True
    except Exception:
        ok_lvs = False
    check("cli lvs --json", ok_lvs, out.strip()[:120])
    c, out = cli("ls", "--lv", "root", lvmfs, "/")
    check("cli --lv ls works", c == 0, out.strip()[:100])
    c, out = cli("fsinfo", "--lv", "root", lvmfs)
    check("cli --lv fsinfo ext4", c == 0 and "kind: ext4" in out, out.strip()[:100])
    c, out = cli("ls", "--lv", "nope", lvmfs, "/")
    check("cli --lv missing errors", c != 0 and "not found" in out, out.strip()[:100])
    c, out = cli("ls", "--lv", "root", "--partition", "1", lvmfs, "/")
    check("cli --lv+--partition rejected", c != 0 and "cannot be combined" in out, out.strip()[:100])
    lvmraw = os.path.join(IMG, "lvm.img")
    if os.path.exists(lvmraw):
        c, out = cli("lvs", lvmraw)
        check("cli lvs flags unsupported",
              c == 0 and "thinlv" in out and "unavailable" in out and "stripe_count 2" in out,
              out.strip()[:160])

    # put: xattrs are not copied unless asked, and that is announced
    src = os.path.join(tmp, "h.txt")
    with open(src, "wb") as f:
        f.write(b"hi")
    original = climod._host_xattrs
    climod._host_xattrs = lambda p: [("security.selinux", b"u:object_r:vendor_file:s0\x00")]
    try:
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            climod.main(["put", img, src, "/hx.txt"])
        check("cli put warns about dropped xattr",
              "not copied" in err.getvalue() and "--preserve-xattr" in err.getvalue(),
              err.getvalue().strip()[:80])
        with contextlib.redirect_stdout(io.StringIO()):
            climod.main(["put", img, src, "/hx2.txt", "--preserve-xattr"])
        fs = q.open(img).filesystem()
        check("cli put --preserve-xattr copies",
              fs.getxattr("/hx2.txt", "security.selinux") == b"u:object_r:vendor_file:s0\x00")
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            climod.main(["put", "images/sq_gzip.img".replace("images/", IMG + "/"),
                         src, "/x.txt"])
    finally:
        climod._host_xattrs = original

    _sh.rmtree(tmp, ignore_errors=True)


def t_write_rollback():
    """A write that does not fit must not take the volume with it.

    FAT used to leak the partial cluster chain and hand out a cluster past the
    end of the image; ext4 used to add the blocks back to a superblock counter
    it had never decremented.  Both are silent corruption with no crash.
    """
    print("write rollback")
    import shutil as _sh
    import tempfile

    tmp = tempfile.mkdtemp(prefix="qfsroll")
    try:
        # FAT16: 8 MiB volume, 20 MiB file
        fat = os.path.join(tmp, "f16.img")
        q.mkfs(fat, "fat16", size=8 << 20, force=True)
        fs = q.open(fat, writable=True).filesystem()
        try:
            fs.write_file("/big", b"x" * (20 << 20))
            check("fat oversize write fails", False, "no error raised")
        except Exception as e:
            check("fat oversize write fails", "space" in str(e).lower() or "past end" in str(e),
                  str(e))
        check("fat no stray /big", not fs.exists("/big"))
        reopened = q.open(fat, writable=True).filesystem()
        try:
            reopened.write_file("/small", b"hello")
            check("fat volume still writable after ENOSPC", True)
        except Exception as e:
            check("fat volume still writable after ENOSPC", False, str(e))
        check("fat small file readable", q.open(fat).filesystem().read_file("/small") == b"hello")
        if _which("fsck.fat"):
            rc, out = _run(["fsck.fat", "-n", fat], rc=True)
            check("fat fsck clean after ENOSPC", rc == 0, out.strip()[:120])

        # ext4: 4 MiB volume, 8 MiB file
        ext = os.path.join(tmp, "e4.img")
        q.mkfs(ext, "ext4", size=4 << 20, force=True)
        fs = q.open(ext, writable=True).filesystem()
        try:
            fs.write_file("/big", b"y" * (8 << 20))
            check("ext4 oversize write fails", False, "no error raised")
        except Exception as e:
            check("ext4 oversize write fails", "not enough free blocks" in str(e), str(e))
        fs2 = q.open(ext, writable=True).filesystem()
        try:
            fs2.write_file("/small", b"hello")
            check("ext4 volume still writable after ENOSPC", True)
        except Exception as e:
            check("ext4 volume still writable after ENOSPC", False, str(e))
        if _which("e2fsck"):
            rc, out = _run(["e2fsck", "-fn", ext], rc=True)
            check("ext4 free count not doubled after ENOSPC", rc == 0, out.strip()[-160:])
    finally:
        _sh.rmtree(tmp, ignore_errors=True)


def t_target_forms():
    """`image:/path` must split only on `:/`; a bare colon belongs to the
    file name.  `image path` and `image:/path` must agree."""
    print("cli target forms")
    import shutil as _sh
    import tempfile
    from qemu_fs_cli.cli import _split_target

    check("split on :/", _split_target("a.img:/etc") == ("a.img", "/etc"))
    check("bare colon kept", _split_target("weird:name.img") == ("weird:name.img", None))
    check("iso timestamp kept",
          _split_target("disk-2026-12-15T14:00:00.qcow2")
          == ("disk-2026-12-15T14:00:00.qcow2", None))
    check("d:1/ kept", _split_target("d:1/x.img") == ("d:1/x.img", None))
    check("drive letter kept", _split_target("C:/x.img") == ("C:/x.img", None))

    tmp = tempfile.mkdtemp(prefix="qfscolon")
    try:
        odd = os.path.join(tmp, "weird:name.img")
        _sh.copyfile(os.path.join(IMG, "ext4.img"), odd)

        def cli(*a):
            return _run([sys.executable, "-m", "qemu_fs_cli", *a], rc=True)

        c, out = cli("info", odd)
        check("cli info opens colon file name", c == 0 and "format: raw" in out, out.strip()[:80])
        c, out = cli("ls", odd + ":/")
        check("cli ls from colon file name", c == 0 and "/hello.txt" in out, out.strip()[:80])
        c, out = cli("xattr", odd + ":/nope")
        check("cli xattr missing path is an error", c != 0 and "nope" in out, out.strip()[:70])
    finally:
        _sh.rmtree(tmp, ignore_errors=True)


def t_apfs():
    """APFS read-only: generated unsealed/sealed/multi-volume images, xattrs,
    sparse + fragmented extents, symlinks, decmpfs compression, encrypted
    volumes and the CLI."""
    print("apfs")
    import make_apfs as apfsgen
    tmp = tempfile.mkdtemp(prefix="qfsapfs")
    try:
        apfsgen.make_all(tmp)
        basic = os.path.join(tmp, "apfs_basic.img")
        sealed = os.path.join(tmp, "apfs_sealed.img")
        multi = os.path.join(tmp, "apfs_multi.img")
        encrypted = os.path.join(tmp, "apfs_encrypted.img")
        plainrsrc = os.path.join(tmp, "apfs_plain_rsrc.img")
        group = os.path.join(tmp, "apfs_group.img")
        biginode = os.path.join(tmp, "apfs_biginode.img")
        collide = os.path.join(tmp, "apfs_collide.img")
        unicode_img = os.path.join(tmp, "apfs_unicode.img")
        hugesize = os.path.join(tmp, "apfs_huge_size.img")
        cmphuge = os.path.join(tmp, "apfs_cmp_huge.img")
        MARK = 0x0800_0000_0000_0000

        img = q.open(basic)
        fs = img.filesystem()
        check("apfs basic kind", fs.kind_name == "apfs", fs.kind_name)
        info = fs.info()
        check("apfs fsinfo block size", str(info.get("block_size")) == "4096", str(info.get("block_size")))
        check("apfs fsinfo volume name", "Data" in str(info.get("volume_0")), str(info.get("volume_0")))
        caps = fs.capabilities()
        check("apfs read-only capabilities",
              caps.get("read") is True and caps.get("write") is False and
              caps.get("create") is False and caps.get("xattr") is True, str(caps))
        check("apfs not writable", fs.writable() is False)

        top = fs.ls("/")
        check("apfs top level mounts volume", [e.name for e in top] == ["Data"], str([e.name for e in top]))
        root = fs.ls("/Data")
        names = [e.name for e in root]
        check("apfs root hides pseudo entries",
              "root" not in names and "private-dir" not in names and
              "hello.txt" in names and "docs" in names and "中文目录" in names, str(names))
        check("apfs root entry count", len(names) == 15, len(names))
        st = fs.stat("/Data/hello.txt")
        check("apfs stat basic", st.size == 11 and st.is_dir is False and
              (st.mode & 0o170000) == 0o100000 and (st.mode & 0o777) == 0o644 and
              st.link_target is None, f"{st.size} {oct(st.mode)}")
        check("apfs stat inode", st.inode == 19 and st.nlink == 1, f"{st.inode}/{st.nlink}")
        check("apfs stat mtime", "2023-11-14" in st.mtime, st.mtime)
        ds = fs.stat("/Data/docs")
        check("apfs stat dir", ds.is_dir and (ds.mode & 0o777) == 0o755 and ds.size == 0, f"{ds.is_dir} {ds.size}")
        check("apfs docs mtime", "2023-11-14" in ds.mtime, ds.mtime)
        check("apfs read hello", fs.read_text("/Data/hello.txt") == "hello apfs\n")
        check("apfs read nested", fs.read_text("/Data/docs/readme.txt") == "readme in docs\n")
        check("apfs read empty", fs.read_file("/Data/docs/empty.bin") == b"")
        check("apfs read_range", fs.read_range("/Data/hello.txt", 6, 4) == b"apfs")
        multi_data = fs.read_file("/Data/multi.bin")
        check("apfs multi-extent reversed", multi_data == b"A" * 4096 + b"B" * 3404, len(multi_data))
        check("apfs multi-extent tail", fs.read_range("/Data/multi.bin", 4091, 10) == b"AAAAABBBBB")
        sp = fs.read_file("/Data/sparse.bin")
        want_sp = bytes(range(256)) * 16 + b"\0" * 8192 + b"TAIL" * 1024
        check("apfs sparse holes", sp == want_sp and fs.stat("/Data/sparse.bin").size == 16384,
              f"{len(sp)}")
        check("apfs read many", fs.read_text("/Data/many/f069.txt") == "file number 69\n")
        check("apfs read unicode", fs.read_text("/Data/中文目录/文件.txt") == "中文内容\n")

        check("apfs readlink rel", fs.readlink("/Data/link-rel") == "hello.txt", fs.readlink("/Data/link-rel"))
        check("apfs readlink docs", fs.readlink("/Data/docs/link-docs") == "readme.txt")
        check("apfs readlink abs", fs.readlink("/Data/link-abs") == "/docs/readme.txt")
        check("apfs readlink dir", fs.readlink("/Data/link-dir") == "docs")
        lst = fs.stat("/Data/link-rel")
        check("apfs stat symlink itself", lst.is_symlink and lst.link_target == "hello.txt", str(lst.link_target))
        check("apfs follow rel symlink", fs.read_text("/Data/link-rel") == "hello apfs\n")
        check("apfs follow abs symlink", fs.read_text("/Data/link-abs") == "readme in docs\n")
        check("apfs follow dir symlink", fs.read_text("/Data/link-dir/readme.txt") == "readme in docs\n")

        check("apfs listxattr", fs.listxattr("/Data/attrs.txt") ==
              ["user.comment", "user.empty", "user.large"], str(fs.listxattr("/Data/attrs.txt")))
        check("apfs getxattr embed", fs.getxattr("/Data/attrs.txt", "user.comment") == b"hello xattr")
        check("apfs getxattr empty", fs.getxattr("/Data/attrs.txt", "user.empty") == b"")
        big_x = bytes((i * 37) & 0xFF for i in range(9000))
        check("apfs getxattr stream", fs.getxattr("/Data/attrs.txt", "user.large") == big_x)
        check("apfs listxattr plain file", fs.listxattr("/Data/hello.txt") == [])

        comp = b"The quick brown fox jumps over the lazy dog. " * 200
        big = (b"0123456789abcdef" * 4096) * 3 + b"tail-end"
        plain = b"plain compressed payload " * 40
        lzbm = b"LZBITMAP uncompressed-chunk payload! " * 9
        check("apfs zlib attr", fs.read_file("/Data/comp_zlib.txt") == comp)
        check("apfs zlib attr size", fs.stat("/Data/comp_zlib.txt").size == len(comp))
        check("apfs zlib rsrc", fs.read_file("/Data/comp_zlib_rsrc.bin") == big)
        check("apfs zlib rsrc range", fs.read_range("/Data/comp_zlib_rsrc.bin", 65500, 1500) == big[65500:67000])
        check("apfs plain attr", fs.read_file("/Data/comp_plain.txt") == plain)
        check("apfs lzbitmap rsrc", fs.read_file("/Data/comp_zbm_rsrc.bin") == lzbm)
        check("apfs lzbitmap rsrc size", fs.stat("/Data/comp_zbm_rsrc.bin").size == len(lzbm))

        for op, args in [
            ("create", ("/Data/new.txt", b"x")),
            ("mkdir", ("/Data/newdir",)),
            ("write_file", ("/Data/hello.txt", b"x")),
            ("remove", ("/Data/hello.txt",)),
            ("setxattr", ("/Data/hello.txt", "user.a", b"1")),
            ("removexattr", ("/Data/attrs.txt", "user.comment")),
        ]:
            try:
                getattr(fs, op)(*args)
                check(f"apfs read-only {op}", False, "no error")
            except (RuntimeError, OSError) as e:
                check(f"apfs read-only {op}", "read-only" in str(e), str(e)[:80])
        try:
            fs.read_file("/Data/nope.txt")
            check("apfs missing path errors", False)
        except (RuntimeError, OSError) as e:
            check("apfs missing path errors", "no such file" in str(e), str(e)[:80])

        # sealed volume: hashed/header-less catalog + file extent tree
        sfs = q.open(sealed).filesystem()
        sinfo = sfs.info()
        check("apfs sealed kind", sfs.kind_name == "apfs")
        check("apfs sealed flag reported", "sealed=yes" in str(sinfo.get("volume_0")), str(sinfo.get("volume_0")))
        sroot = [e.name for e in sfs.ls("/System")]
        check("apfs sealed root", sorted(sroot) == ["hello.txt", "link", "usr"], str(sroot))
        susr = [e.name for e in sfs.ls("/System/usr")]
        check("apfs sealed multi-level catalog", len(susr) == 42 and "mod39.txt" in susr, len(susr))
        check("apfs sealed read hello", sfs.read_text("/System/hello.txt") == "sealed hello\n")
        check("apfs sealed read nested", sfs.read_file("/System/usr/lib.txt") == b"sealed library payload\n" * 30)
        check("apfs sealed read deep file", sfs.read_text("/System/usr/mod39.txt") == "module 39\n")
        ssp = sfs.read_file("/System/usr/sparse.bin")
        check("apfs sealed fext sparse", ssp == b"HEAD" * 1024 + b"\0" * 4096 + b"TAIL" * 1024, len(ssp))
        check("apfs sealed symlink", sfs.readlink("/System/link") == "usr/lib.txt" and
              sfs.read_text("/System/link") == "sealed library payload\n" * 30)

        # 1 GiB sparse container with two volumes, duplicate names, different
        # normalization modes
        mfs = q.open(multi).filesystem()
        check("apfs multi top", [e.name for e in mfs.ls("/")] == ["Data", "Data#1"],
              str([e.name for e in mfs.ls("/")]))
        check("apfs multi fsinfo", "volume_count" in mfs.info() and str(mfs.info().get("volume_count")) == "2",
              str(mfs.info().get("volume_count")))
        check("apfs multi vol1", mfs.read_text("/Data/who.txt") == "volume one\n")
        check("apfs multi vol2", mfs.read_text("/Data#1/who.txt") == "volume two\n")
        check("apfs multi case-insensitive lookup", mfs.read_text("/Data/SHARED/casename.txt") == "mixed case\n")
        check("apfs multi case-sensitive volume", mfs.read_text("/Data#1/shared/CaseName.txt") == "second mixed case\n")
        for bad in ("/Data#1/shared/casename.txt", "/Data#1/SHARED/who.txt", "/Data#1/shared/CASENAME.TXT"):
            try:
                mfs.read_text(bad)
                check(f"apfs multi case-sensitive reject {bad}", False)
            except (RuntimeError, OSError):
                check(f"apfs multi case-sensitive reject {bad}", True)
        check("apfs multi shared dirs distinct",
              mfs.stat("/Data/shared").inode == 16 and mfs.stat("/Data#1/shared").inode == 16)

        # encrypted volume: listed but unavailable with a clear error
        efs = q.open(encrypted).filesystem()
        einfo = efs.info()
        check("apfs encrypted listed", [e.name for e in efs.ls("/")] == ["Locked"])
        check("apfs encrypted info", "encrypted=yes" in str(einfo.get("volume_0")) and
              "not supported" in str(einfo.get("volume_0")), str(einfo.get("volume_0")))
        try:
            efs.ls("/Locked")
            check("apfs encrypted ls errors", False)
        except (RuntimeError, OSError) as e:
            check("apfs encrypted ls errors", "encrypted" in str(e) and "not supported" in str(e), str(e)[:90])

        # plain resource fork (absolute offset table, type 10)
        pfs = q.open(plainrsrc).filesystem()
        want_p = b"plain resource fork payload " * 100
        check("apfs plain rsrc", pfs.read_file("/Plain/plain_rsrc.txt") == want_p)
        check("apfs plain rsrc stat", pfs.stat("/Plain/plain_rsrc.txt").size == len(want_p))
        check("apfs plain rsrc range", pfs.read_range("/Plain/plain_rsrc.txt", 10, 50) == want_p[10:60])

        # CLI against an APFS image
        def cli(*a):
            return _run([sys.executable, "-m", "qemu_fs_cli", *a], rc=True)

        c, out = cli("ls", basic + ":/Data")
        check("apfs cli ls", c == 0 and "hello.txt" in out and "docs" in out, out[:80])
        c, out = cli("cat", basic + ":/Data/docs/readme.txt")
        check("apfs cli cat", c == 0 and out == "readme in docs\n", out[:60])
        c, out = cli("fsinfo", basic)
        check("apfs cli fsinfo", c == 0 and "kind: apfs" in out and "Data" in out, out[:120])
        c, out = cli("stat", basic + ":/Data/hello.txt")
        check("apfs cli stat", c == 0 and "inode: 19" in out and "0644" in out, out[:100])
        c, out = cli("xattr", basic + ":/Data/attrs.txt")
        check("apfs cli xattr", c == 0 and "user.comment" in out and "user.large" in out, out[:100])
        c, out = cli("getxattr", basic + ":/Data/attrs.txt", "user.comment")
        check("apfs cli getxattr", c == 0 and out == "hello xattr", out[:40])
        outdir = os.path.join(tmp, "extract")
        c, out = cli("extract", basic, outdir, "--allow-symlinks", "--allow-absolute-symlinks")
        ex = os.path.join(outdir, "Data")
        ok = (c == 0 and os.path.isfile(os.path.join(ex, "hello.txt")) and
              open(os.path.join(ex, "hello.txt"), "rb").read() == b"hello apfs\n" and
              os.path.getsize(os.path.join(ex, "multi.bin")) == 7500 and
              os.path.isfile(os.path.join(ex, "many", "f069.txt")) and
              os.path.islink(os.path.join(ex, "link-rel")))
        check("apfs cli extract", ok, out[-120:])

        # Volume group with system inode space (macOS 11+ layout): both
        # volumes carry the VOLGRP feature bit, but the root inode is 2 and
        # only the System volume's non-reserved inodes have bit 59 set.
        gfs = q.open(group).filesystem()
        check("apfs group top", [e.name for e in gfs.ls("/")] == ["Data", "System"],
              str([e.name for e in gfs.ls("/")]))
        check("apfs group system root", [e.name for e in gfs.ls("/System")] == ["hello.txt", "usr"],
              str([e.name for e in gfs.ls("/System")]))
        gst = gfs.stat("/System/hello.txt")
        check("apfs group marked inode64", gst.inode64 == (MARK | 16) and gst.inode == 16,
              f"{gst.inode64:#x}/{gst.inode}")
        check("apfs group read system", gfs.read_text("/System/hello.txt") == "system hello\n")
        check("apfs group read system nested", gfs.read_text("/System/usr/lib.txt") == "system library\n")
        check("apfs group system dir listing", [e.name for e in gfs.ls("/System/usr")] == ["lib.txt"])
        check("apfs group data root", [e.name for e in gfs.ls("/Data")] == ["Users"])
        check("apfs group read data", gfs.read_text("/Data/Users/note.txt") == "user data\n")
        check("apfs group data inode64 normal", gfs.stat("/Data/Users/note.txt").inode64 == 17)
        c, out = cli("stat", group + ":/System/hello.txt")
        check("apfs cli stat inode64", c == 0 and str(MARK | 16) in out, out[:100])

        # One 64-bit inode without a collision.
        bfs = q.open(biginode).filesystem()
        bst = bfs.stat("/Data/big.txt")
        check("apfs big inode64", bst.inode64 == (MARK | 16) and bst.inode == 16,
              f"{bst.inode64:#x}/{bst.inode}")
        check("apfs big inode read", bfs.read_file("/Data/big.txt") == b"big inode payload\n")

        # Two inodes with the same low 32 bits must not resolve to each other.
        cfs = q.open(collide).filesystem()
        cnames = [e.name for e in cfs.ls("/Data")]
        check("apfs collide listing", cnames == ["small.txt", "victim.txt"], str(cnames))
        vst = cfs.stat("/Data/victim.txt")
        sst = cfs.stat("/Data/small.txt")
        check("apfs collide same u32 view", vst.inode == 16 and sst.inode == 16,
              f"{vst.inode}/{sst.inode}")
        check("apfs collide inode64 distinct", vst.inode64 == (MARK | 16) and sst.inode64 == 16,
              f"{vst.inode64:#x}/{sst.inode64}")
        check("apfs collide victim size", vst.size == 32 and sst.size == 15, f"{vst.size}/{sst.size}")
        check("apfs collide victim content", cfs.read_file("/Data/victim.txt") ==
              b"victim contents are much longer\n")
        check("apfs collide small content", cfs.read_file("/Data/small.txt") == b"small contents\n")
        c, out = cli("cat", collide + ":/Data/victim.txt")
        check("apfs cli collide victim", c == 0 and out == "victim contents are much longer\n", out[:60])

        # Unicode normalization (NFD on disk, NFC and uppercase queries).
        ufs = q.open(unicode_img).filesystem()
        check("apfs unicode NFD query", ufs.read_text("/Data/cafe\u0301.txt") == "unicode payload\n")
        check("apfs unicode NFC query", ufs.read_text("/Data/caf\u00e9.txt") == "unicode payload\n")
        check("apfs unicode uppercase NFC query", ufs.read_text("/Data/CAF\u00c9.TXT") == "unicode payload\n")
        try:
            ufs.read_text("/Data/cafe.txt")
            check("apfs unicode reject missing", False)
        except (RuntimeError, OSError):
            check("apfs unicode reject missing", True)

        # Malformed huge sizes must raise errors, never abort the process.
        hfs = q.open(hugesize).filesystem()
        hst = hfs.stat("/Data/huge.bin")
        check("apfs huge sparse stat", hst.size == (1 << 32) + 65536, hst.size)
        check("apfs huge sparse range head", hfs.read_range("/Data/huge.bin", 0, 10) == b"\0" * 10)
        check("apfs huge sparse range tail",
              hfs.read_range("/Data/huge.bin", hst.size - 8, 32) == b"\0" * 8)
        try:
            hfs.read_file("/Data/huge.bin")
            check("apfs huge read_file rejects", False)
        except (RuntimeError, OSError) as e:
            check("apfs huge read_file rejects", "1 GiB" in str(e) and "read_range" in str(e), str(e)[:80])

        chfs = q.open(cmphuge).filesystem()
        cst = chfs.stat("/Data/cmpbig.txt")
        check("apfs huge decmpfs stat", cst.size == 1 << 39, cst.size)
        try:
            chfs.read_file("/Data/cmpbig.txt")
            check("apfs huge decmpfs read_file rejects", False)
        except (RuntimeError, OSError) as e:
            check("apfs huge decmpfs read_file rejects", "1 GiB" in str(e), str(e)[:80])
        try:
            chfs.read_range("/Data/cmpbig.txt", 0, 10)
            check("apfs huge decmpfs read_range rejects", False)
        except (RuntimeError, OSError) as e:
            check("apfs huge decmpfs read_range rejects", "limit" in str(e), str(e)[:90])

        xfs = q.open(os.path.join(tmp, "apfs_xattr_huge.img")).filesystem()
        check("apfs huge xattr listed", xfs.listxattr("/Data/xattr.bin") == ["user.big"])
        try:
            xfs.getxattr("/Data/xattr.bin", "user.big")
            check("apfs huge xattr rejects", False)
        except (RuntimeError, OSError) as e:
            check("apfs huge xattr rejects", "too large" in str(e) and "limit" in str(e), str(e)[:90])
        check("apfs huge xattr file still readable", xfs.read_text("/Data/xattr.bin") == "tiny file\n")
    finally:
        shutil.rmtree(tmp, ignore_errors=True)




def t_ux_101():
    """Usability fixes from the 1.10.0 fresh-user audit: standard exceptions,
    full-path errors, flush, mkdir -p, auto-created import dest, metadata schema,
    CLI option placement, put safety, backup reuse, Rust multi-partition guard,
    extract flags, feedback text, walk truncation notice and root xattrs."""
    print("ux polish 1.10.1")
    import contextlib
    import io
    import json as _json
    import qemu_fs_cli.cli as climod
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    binp = os.path.join(root, "target", "release", "qemu-fs")
    tmp = tempfile.mkdtemp(prefix="qfsux")
    img = os.path.join(tmp, "ux.img")
    try:
        q.mkfs(img, "ext4", size=32 << 20)
        h = q.open(img, writable=True)
        fs = h.filesystem()
        fs.mkdir("/d")
        fs.write_text("/f", "x")
        fs.symlink("/dangling", "/no/target")

        # --- exception types and path context ---
        for label, fn, cls, needles in (
            ("stat missing", lambda: fs.stat("/nope"), FileNotFoundError, ("/nope", "missing component")),
            ("mkdir missing parent", lambda: fs.mkdir("/no/such/dir"), FileNotFoundError,
             ("/no/such/dir", "no/such", "no")),
            ("rename missing parent", lambda: fs.rename("/f", "/nodir/y"), FileNotFoundError,
             ("rename destination", "/nodir/y")),
            ("mkdir existing file", lambda: fs.mkdir("/f"), FileExistsError, ("already exists",)),
            ("read file on dir", lambda: fs.read_file("/d"), IsADirectoryError, ("/d", "is a directory")),
            ("open missing", lambda: fs.open("/zzz"), FileNotFoundError, ("/zzz",)),
            ("list a file", lambda: fs.ls("/f"), NotADirectoryError, ("/f", "not a directory")),
        ):
            try:
                fn()
                check(f"ux {label} raises {cls.__name__}", False, "no error")
            except cls as e:
                msg = str(e)
                check(f"ux {label} raises {cls.__name__}",
                      all(n in msg for n in needles), msg[:140])
        try:
            fs.open("/f", "ab")
            check("ux invalid mode still ValueError", False, "no error")
        except ValueError:
            check("ux invalid mode still ValueError", True)
        try:
            q.open(os.path.join(tmp, "missing.img"))
            check("ux open missing host image FileNotFoundError", False, "no error")
        except FileNotFoundError as e:
            check("ux open missing host image FileNotFoundError", "missing.img" in str(e), str(e)[:120])
        try:
            fs.import_tree(os.path.join(tmp, "missing-src"), "/should-not-exist")
            check("ux import_tree missing source FileNotFoundError", False, "no error")
        except FileNotFoundError as e:
            check("ux import_tree missing source FileNotFoundError",
                  "missing-src" in str(e) and not fs.exists("/should-not-exist"), str(e)[:140])
        try:
            fs.mkdir("/partial/..", parents=True)
            check("ux mkdir parents rejects .. without partial", False, "no error")
        except RuntimeError as e:
            check("ux mkdir parents rejects .. without partial",
                  "'..'" in str(e) and not fs.exists("/partial"), str(e)[:140])

        # --- flush is explicit on writers, no-op on readers ---
        wr = fs.open("/flush.bin", "wb")
        wr.write(b"abc")
        try:
            wr.flush()
            check("ux writer flush raises", False, "no error")
        except NotImplementedError as e:
            check("ux writer flush raises", "close()" in str(e) and "flush()" in str(e), str(e))
        check("ux writer repr mentions pending", "pending=3" in repr(wr), repr(wr))
        wr.close()
        check("ux writer close after flush error commits", fs.read_text("/flush.bin") == "abc")
        with fs.open("/flush.bin") as rd:
            rd.flush()
        check("ux reader flush stays no-op", True)
        wr = None
        rd = None

        # --- mkdir parents / import-tree auto-create ---
        fs.mkdir("/p/q/r", parents=True)
        fs.mkdir("/p/q/r", parents=True)
        check("ux mkdir parents idempotent", fs.stat("/p/q/r").is_dir)
        try:
            fs.mkdir("/f/child", parents=True)
            check("ux mkdir parents rejects file component", False, "no error")
        except (NotADirectoryError, FileExistsError) as e:
            check("ux mkdir parents rejects file component", "not a directory" in str(e), str(e))
        host = os.path.join(tmp, "host")
        os.makedirs(os.path.join(host, "sub"))
        with open(os.path.join(host, "sub", "x.txt"), "wb") as f:
            f.write(b"imported")
        n = fs.import_tree(host, "/auto/deep")
        check("ux import_tree auto-creates dest",
              n == 1 and fs.read_text("/auto/deep/sub/x.txt") == "imported", str(n))
        try:
            fs.import_tree(host, "/f")
            check("ux import_tree rejects file dest", False, "no error")
        except NotADirectoryError as e:
            check("ux import_tree rejects file dest", "not a directory" in str(e), str(e))
        # import_tree merge policies + conflict preflight (no partial writes)
        mh = os.path.join(tmp, "mergetree")
        os.makedirs(os.path.join(mh, "sub"))
        with open(os.path.join(mh, "sub", "a.txt"), "wb") as f:
            f.write(b"v1")
        os.symlink("sub/a.txt", os.path.join(mh, "rel_link"))
        fs.import_tree(mh, "/merged")
        with open(os.path.join(mh, "sub", "a.txt"), "wb") as f:
            f.write(b"v2")
        with open(os.path.join(mh, "sub", "new.txt"), "wb") as f:
            f.write(b"new")
        try:
            fs.import_tree(mh, "/merged")
            check("ux import_tree merge default refuses existing", False, "no error")
        except (FileExistsError, RuntimeError) as e:
            check("ux import_tree merge default refuses existing",
                  "--overwrite" in str(e) and fs.read_text("/merged/sub/a.txt") == "v1"
                  and not fs.exists("/merged/sub/new.txt"), str(e)[:140])
        n = fs.import_tree(mh, "/merged", overwrite=True)
        check("ux import_tree merge overwrite",
              n == 3 and fs.read_text("/merged/sub/a.txt") == "v2"
              and fs.read_text("/merged/sub/new.txt") == "new"
              and fs.stat("/merged/rel_link").is_symlink
              and fs.readlink("/merged/rel_link") == "sub/a.txt", str(n))
        with open(os.path.join(mh, "sub", "a.txt"), "wb") as f:
            f.write(b"v3")
        with open(os.path.join(mh, "sub", "newer.txt"), "wb") as f:
            f.write(b"newer")
        n = fs.import_tree(mh, "/merged", skip_existing=True)
        check("ux import_tree merge skip_existing",
              n == 1 and fs.read_text("/merged/sub/a.txt") == "v2"
              and fs.read_text("/merged/sub/newer.txt") == "newer", str(n))
        # ENOTEMPTY is an OSError now and uses the ext4 wording
        fs.mkdir("/nonempty")
        fs.write_text("/nonempty/x", "x")
        try:
            fs.remove("/nonempty")
            check("ux remove non-empty dir OSError", False, "no error")
        except OSError as e:
            check("ux remove non-empty dir OSError",
                  "ext4:" in str(e) and "directory not empty" in str(e), str(e)[:120])

        # --- Entry metadata schema ---
        e = fs.stat("/p/q/r")
        d = e.to_dict()
        check("ux Entry.to_dict mode is int + mode_str",
              isinstance(d["mode"], int) and d["mode_str"] == f"{d['mode'] & 0o7777:04o}"
              and d["mode_str"] == "0755", repr((d["mode"], d["mode_str"])))
        check("ux Entry mtime_unix", isinstance(e.mtime_unix, int) and d["mtime_unix"] == e.mtime_unix)

        # --- root xattr on ext4 ---
        check("ux ext root xattr supported", fs.supports("xattr") and fs.listxattr("/") == [])
        fs.setxattr("/", "user.ux", b"root")
        check("ux ext root xattr set/get",
              fs.listxattr("/") == ["user.ux"] and fs.getxattr("/", "user.ux") == b"root")
        fs.removexattr("/", "user.ux")
        check("ux ext root xattr remove", fs.listxattr("/") == [])
        fs.setxattr("/f", "user.ux", b"file")
        del h, fs
        gc.collect()

        def cli(*a, cwd=None):
            p = subprocess.run([sys.executable, "-m", "qemu_fs_cli", *a],
                               capture_output=True, text=True, cwd=cwd)
            return p.returncode, (p.stdout or "") + (p.stderr or "")

        def rcli(*a, cwd=None):
            p = subprocess.run([binp, *a], capture_output=True, text=True, cwd=cwd)
            return p.returncode, (p.stdout or "") + (p.stderr or "")

        # --- global options after subcommand, clear errors, schema ---
        c, out = cli("ls", "-f", "raw", img, "/")
        check("ux pycli -f after subcommand", c == 0 and "/f" in out, out.strip()[:100])
        c, out = cli("ls", "--partition", "1", os.path.join(IMG, "dual.img"), "/")
        check("ux pycli --partition after subcommand", c == 0 and "hello" in out.lower(), out.strip()[:100])
        c, out = cli("ls", "--partition", "9", img, "/")
        check("ux pycli bad partition no Python hint",
              c != 0 and "partition 9 not found" in out and "partitions()" not in out
              and "qemu-fs partitions" in out, out.strip()[:160])
        c, out = cli("walk", img, "/", "--depth", "0")
        check("ux pycli walk depth 0 clear", c != 0 and "--depth must be between 1 and 32" in out
              and "max_depth" not in out, out.strip()[:120])
        c, out = cli("stat", "--json", img + ":/")
        try:
            sj = _json.loads(out)
            ok = (isinstance(sj["mode"], int) and sj["mode_str"] == "0755"
                  and isinstance(sj["mtime_unix"], int) and sj["xattr_supported"] is True)
        except Exception:
            ok = False
        check("ux pycli stat json schema + root xattr", ok, out.strip()[:160])
        c, out = cli("stat", img + ":/")
        check("ux pycli stat root xattrs", c == 0 and "xattr: none on this inode" in out,
              out.strip()[-100:])

        # --- empty listings and walk depth note ---
        fs = q.open(img, writable=True).filesystem()
        fs.mkdir("/empty")
        fs.mkdir("/leaf/empty", parents=True)
        fs.mkdir("/g1/g2/g3", parents=True)
        fs.write_text("/g1/g2/g3/leaf", "leaf")
        del fs; gc.collect()
        c, out = cli("ls", img, "/empty")
        check("ux pycli empty ls", c == 0 and out.strip() == "(empty)", out.strip())
        c, out = cli("partitions", img)
        check("ux pycli empty partitions", c == 0 and "no partition table found" in out, out.strip())
        c, out = cli("walk", img, "/g1", "--depth", "1")
        check("ux pycli walk depth note",
              c == 0 and "/g1/g2" in out and "depth limit 1 reached" in out, out.strip())
        c, out = cli("walk", img, "/leaf", "--depth", "1")
        check("ux pycli walk empty boundary no false note",
              c == 0 and "depth limit" not in out, out.strip())
        c, out = cli("stat", "--no-follow", img + ":/dangling")
        check("ux pycli stat no-follow dangling symlink",
              c == 0 and "symlink not followed" in out, out.strip()[:160])
        c, out = cli("ls", "--json", img, "/")
        try:
            lj = _json.loads(out)
            fe = next(x for x in lj if x["name"] == "f")
            ok = (isinstance(fe["mode"], int) and fe["mode_str"] == "0644"
                  and isinstance(fe["mtime_unix"], int))
        except Exception:
            ok = False
        check("ux pycli ls json schema", ok, out.strip()[:160])

        # --- put guard / clarity ---
        src = os.path.join(tmp, "src.txt")
        with open(src, "wb") as f:
            f.write(b"new-content")
        hostrel = os.path.join(tmp, "hvictim.txt")
        with open(hostrel, "wb") as f:
            f.write(b"host")
        c, out = rcli("put", img, src, "./hvictim.txt", cwd=tmp)
        check("ux rust put refuses swapped path", c != 0 and "existing host path" in out, out.strip()[:140])
        c, out = cli("put", img, src, "./hvictim.txt", cwd=tmp)
        check("ux pycli put refuses swapped path", c != 0 and "existing host path" in out, out.strip()[:140])
        c, out = rcli("put", img + ":/clear.txt", src)
        check("ux rust put message", c == 0 and "copied host" in out and "image:/clear.txt" in out, out.strip())
        c, out = cli("put", img + ":/clear2.txt", src)
        check("ux pycli put message", c == 0 and "copied host" in out and "image:/clear2.txt" in out, out.strip())
        c, out = cli("import-tree", img + ":/notfile", src)
        check("ux pycli import-tree file source error",
              c != 0 and "not a directory" in out, out.strip()[:140])
        c, out = rcli("put", img + ":/pdir", tmp)
        check("ux rust put directory source rejected", c != 0 and "is a directory" in out, out.strip()[:140])
        # mkdir -p --mode must not chmod an existing directory (both CLIs)
        fs = q.open(img, writable=True).filesystem(); fs.mkdir("/pmode"); del fs; gc.collect()
        c, out = rcli("mkdir", img, "/pmode", "-p", "--mode", "700")
        fs = q.open(img).filesystem(); m1 = fs.stat("/pmode").mode & 0o7777; del fs; gc.collect()
        c2, out2 = cli("mkdir", img + ":/pmode", "-p", "--mode", "700")
        fs = q.open(img).filesystem(); m2 = fs.stat("/pmode").mode & 0o7777; del fs; gc.collect()
        check("ux mkdir -p --mode keeps existing mode",
              c == 0 and c2 == 0 and m1 == 0o755 and m2 == 0o755, f"{m1:o} {m2:o} {out2[:80]}")

        # --- backup reuse / strict ---
        bak = img + ".bak"
        c, out = cli("mkdir", img + ":/bu1", "--backup")
        check("ux pycli first backup", c == 0 and os.path.exists(bak), out.strip()[:100])
        before = open(bak, "rb").read()
        c, out = cli("mkdir", img + ":/bu2", "--backup")
        check("ux pycli repeated backup reuses",
              c == 0 and "already exists; keeping it" in out, out.strip()[:140])
        check("ux pycli backup preserved", open(bak, "rb").read() == before)
        c, out = cli("mkdir", img + ":/bu3", "--backup-strict")
        check("ux pycli backup strict refuses",
              c != 0 and "refusing to overwrite existing backup" in out, out.strip()[:140])
        c, out = rcli("mkdir", img + ":/rbu1", "--backup")
        check("ux rust first backup", c == 0 and os.path.exists(bak), out.strip()[:100])
        before = open(bak, "rb").read()
        c, out = rcli("mkdir", img + ":/rbu2", "--backup")
        check("ux rust repeated backup reuses",
              c == 0 and "already exists; keeping it" in out, out.strip()[:140])
        check("ux rust backup preserved", open(bak, "rb").read() == before)
        c, out = rcli("mkdir", img + ":/rbu3", "--backup-strict")
        check("ux rust backup strict refuses", c != 0 and "already exists" in out, out.strip()[:140])
        # mkfs --backup-strict alone must enable and enforce the backup
        bimg = os.path.join(tmp, "mkfsbak.img")
        q.mkfs(bimg, "ext4", size=16 << 20)
        c, out = cli("mkfs", bimg, "ext4", "--force", "--backup-strict")
        check("ux pycli mkfs backup-strict creates backup",
              c == 0 and os.path.exists(bimg + ".bak"), out.strip()[:140])
        fs = q.open(bimg, writable=True).filesystem(); fs.write_text("/keepb", "1"); del fs; gc.collect()
        c, out = cli("mkfs", bimg, "ext4", "--force", "--backup-strict")
        fs = q.open(bimg).filesystem(); kept = fs.exists("/keepb"); del fs; gc.collect()
        check("ux pycli mkfs backup-strict refuses existing backup",
              c != 0 and "already exists" in out and kept, out.strip()[:160])

        # --- Rust CLI multi-partition guard + arg validation ---
        dual = os.path.join(IMG, "dual.img")
        c, out = rcli("ls", dual, "/")
        check("ux rust multi fs refuses",
              c != 0 and "multiple filesystems found" in out and "partition 1: fat32" in out
              and "partition 2: ext4" in out and "--partition" in out, out.strip()[:180])
        c, out = rcli("ls", dual, "--partition", "2", "/")
        check("ux rust multi fs explicit partition works", c == 0 and "/hello.txt" in out, out.strip()[:100])
        c, out = rcli("ls", "--partition", "abc", dual, "/")
        check("ux rust bad partition exit 2", c == 2 and "invalid --partition" in out, out.strip()[:120])
        c, out = rcli("walk", dual, "/", "--depth", "0")
        check("ux rust walk depth 0 exit 2", c == 2 and "--depth must be between 1 and 32" in out, out.strip()[:120])
        c, out = rcli("walk", dual, "/", "--depth", "abc")
        check("ux rust walk depth abc exit 2", c == 2 and "invalid --depth" in out, out.strip()[:120])

        # --- Rust CLI extract flags ---
        slimg = os.path.join(tmp, "sl.img")
        q.mkfs(slimg, "ext4", size=16 << 20)
        fs = q.open(slimg, writable=True).filesystem()
        fs.symlink("/rel", "target.txt")
        fs.symlink("/abs", "/etc/target")
        del fs; gc.collect()
        outdir = os.path.join(tmp, "extract-default")
        c, out = rcli("extract", slimg, outdir)
        check("ux rust extract default refuses symlink with CLI hint",
              c != 0 and "--allow-symlinks" in out, out.strip()[:200])
        outdir2 = os.path.join(tmp, "extract-rel")
        c, out = rcli("extract", slimg, outdir2, "--allow-symlinks")
        check("ux rust extract --allow-symlinks still refuses absolute",
              c != 0 and "--allow-absolute-symlinks" in out, out.strip()[:200])
        outdir3 = os.path.join(tmp, "extract-all")
        c, out = rcli("extract", slimg, outdir3, "--allow-symlinks", "--allow-absolute-symlinks")
        check("ux rust extract both flags work",
              c == 0 and os.path.islink(os.path.join(outdir3, "rel"))
              and os.readlink(os.path.join(outdir3, "abs")) == "/etc/target", out.strip()[:160])

        # --- Rust CLI empty ls, walk note, JSON schema, root xattr ---
        c, out = rcli("ls", img, "/empty")
        check("ux rust empty ls", c == 0 and out.strip() == "(empty)", out.strip())
        c, out = rcli("walk", img, "/g1", "--depth", "1")
        check("ux rust walk depth note",
              c == 0 and "/g1/g2" in out and "depth limit 1 reached" in out, out.strip())
        c, out = rcli("walk", img, "/leaf", "--depth", "1")
        check("ux rust walk empty boundary no false note",
              c == 0 and "depth limit" not in out, out.strip())
        c, out = rcli("stat", "--no-follow", img + ":/dangling")
        check("ux rust stat no-follow dangling symlink",
              c == 0 and "symlink not followed" in out, out.strip()[:160])
        c, out = rcli("ls", "--json", img, "/")
        try:
            lj = _json.loads(out)
            fe = next(x for x in lj if x["name"] == "f")
            ok = (isinstance(fe["mode"], int) and fe["mode_str"] == "0644"
                  and isinstance(fe["mtime_unix"], int))
        except Exception:
            ok = False
        check("ux rust ls json schema", ok, out.strip()[:160])
        c, out = rcli("stat", "--json", img + ":/")
        try:
            sj = _json.loads(out)
            ok = (isinstance(sj["mode"], int) and sj["mode_str"] == "0755"
                  and isinstance(sj["mtime_unix"], int) and sj["xattr_supported"] is True)
        except Exception:
            ok = False
        check("ux rust stat json schema + root xattr", ok, out.strip()[:160])
        c, out = rcli("stat", img + ":/")
        check("ux rust stat root xattrs", c == 0 and "xattr: none on this inode" in out,
              out.strip()[-100:])
        # CLI import-tree merge flags / conflict preflight
        mh = os.path.join(tmp, "mergetree")
        c, out = cli("import-tree", img + ":/merged2", mh)
        check("ux pycli import-tree initial", c == 0, out.strip()[:120])
        with open(os.path.join(mh, "sub", "a.txt"), "wb") as f:
            f.write(b"cli-v2")
        with open(os.path.join(mh, "sub", "cli-new.txt"), "wb") as f:
            f.write(b"cli-new")
        c, out = cli("import-tree", img + ":/merged2", mh)
        fs2 = q.open(img).filesystem()
        unchanged = fs2.read_text("/merged2/sub/a.txt") == "v3"
        del fs2; gc.collect()
        check("ux pycli import-tree conflict refuses before write",
              c != 0 and "--overwrite" in out and unchanged, out.strip()[:140])
        c, out = cli("import-tree", img + ":/merged2", mh, "--overwrite")
        fs2 = q.open(img).filesystem()
        okmerge = (fs2.read_text("/merged2/sub/a.txt") == "cli-v2"
                   and fs2.read_text("/merged2/sub/cli-new.txt") == "cli-new")
        del fs2; gc.collect()
        check("ux pycli import-tree --overwrite merges", c == 0 and okmerge, out.strip()[:140])
        c, out = rcli("import-tree", img + ":/merged2", mh, "--skip-existing")
        check("ux rust import-tree --skip-existing", c == 0, out.strip()[:140])
        c, out = cli("--json", "mkdir", img, "/jm")
        check("ux pycli --json write command rejected",
              c == 2 and "--json is not supported" in out, out.strip()[:140])
        c, out = rcli("--json", "mkdir", img, "/jm")
        check("ux rust --json write command rejected",
              c == 2 and "--json is not supported" in out, out.strip()[:140])
        c, out = cli("put", img, src, "/./norm.txt")
        fs2 = q.open(img).filesystem()
        oknorm = "image:/norm.txt" in out and fs2.exists("/norm.txt")
        del fs2; gc.collect()
        check("ux pycli put normalizes dest", c == 0 and oknorm, out.strip()[:140])
        c, out = rcli("put", img, src, "/./norm2.txt")
        fs2 = q.open(img).filesystem()
        oknorm2 = "image:/norm2.txt" in out and fs2.exists("/norm2.txt")
        del fs2; gc.collect()
        check("ux rust put normalizes dest", c == 0 and oknorm2, out.strip()[:140])
        # --- import-tree P2 regressions: skip_existing vs dir, base symlink/.., overwrite safety ---
        ufs = q.open(img, writable=True).filesystem()
        ufs.mkdir("/skdir")
        ufs.write_text("/skdir/keep.txt", "keep")
        ufs.set_meta("/skdir", 0o711, None)
        skh = os.path.join(tmp, "sktree")
        os.makedirs(skh)
        with open(os.path.join(skh, "skdir"), "wb") as f:
            f.write(b"host-file")
        try:
            ufs.import_tree(skh, "/")
            check("ux import_tree file-over-dir default refuses", False, "no error")
        except (FileExistsError, OSError, RuntimeError) as e:
            check("ux import_tree file-over-dir default refuses",
                  "cannot replace directory" in str(e) and "--skip-existing" in str(e), str(e)[:140])
        nskip = ufs.import_tree(skh, "/", skip_existing=True)
        check("ux import_tree skip_existing keeps existing dir vs host file",
              nskip == 0 and ufs.stat("/skdir").is_dir
              and ufs.read_text("/skdir/keep.txt") == "keep", str(nskip))
        check("ux import_tree skip_existing keeps existing dir mode",
              (ufs.stat("/skdir").mode & 0o7777) == 0o711, str(ufs.stat("/skdir").mode))
        ufs.mkdir("/skbase")
        ufs.set_meta("/skbase", 0o711, None)
        skbh = os.path.join(tmp, "skbasehost")
        os.makedirs(skbh)
        ufs.import_tree(skbh, "/skbase", skip_existing=True)
        check("ux import_tree skip_existing preserves existing base mode",
              (ufs.stat("/skbase").mode & 0o7777) == 0o711, str(ufs.stat("/skbase").mode))

        bsh = os.path.join(tmp, "basetree")
        os.makedirs(bsh)
        with open(os.path.join(bsh, "x.txt"), "wb") as f:
            f.write(b"new-base")
        ufs.mkdir("/bdir")
        ufs.write_text("/bdir/x.txt", "orig")
        try:
            ufs.import_tree(bsh, "/bdir/../bdir")
            check("ux import_tree base '..' rejected", False, "no error")
        except (RuntimeError, ValueError) as e:
            check("ux import_tree base '..' rejected",
                  "must not contain '..'" in str(e) and ufs.read_text("/bdir/x.txt") == "orig", str(e)[:140])
        ufs.symlink("/blink", "/bdir")
        try:
            ufs.import_tree(bsh, "/blink")
            check("ux import_tree symlink base preflight detects conflict", False, "no error")
        except (FileExistsError, RuntimeError) as e:
            check("ux import_tree symlink base preflight detects conflict",
                  "already exists" in str(e) and ufs.read_text("/bdir/x.txt") == "orig", str(e)[:140])
        nsbase = ufs.import_tree(bsh, "/blink", skip_existing=True)
        check("ux import_tree symlink base skip_existing keeps existing",
              nsbase == 0 and ufs.read_text("/bdir/x.txt") == "orig", str(nsbase))
        del ufs; gc.collect()
        c, out = cli("import-tree", img + ":/bdir/../bdir", bsh)
        fs2 = q.open(img).filesystem()
        same = fs2.read_text("/bdir/x.txt") == "orig"
        del fs2; gc.collect()
        check("ux pycli import-tree normalizes .. base and refuses conflict",
              c != 0 and same, out.strip()[:140])

        # overwrite must not delete existing entry when target FS cannot hold a symlink
        fatimg = os.path.join(tmp, "uxfat.img")
        q.mkfs(fatimg, "fat32", size=64 << 20)
        fh2 = q.open(fatimg, writable=True)
        ff = fh2.filesystem()
        ff.write_text("/keep.txt", "old-fat")
        del ff, fh2; gc.collect()
        fsh = os.path.join(tmp, "fatover")
        os.makedirs(fsh)
        os.symlink("target-that-does-not-matter", os.path.join(fsh, "sl"))
        fh2 = q.open(fatimg, writable=True)
        ff = fh2.filesystem()
        try:
            ff.import_tree(fsh, overwrite=True)
            okfat = False
        except (RuntimeError, OSError) as e:
            okfat = "symbolic links are not supported" in str(e)
        kept = ff.read_text("/keep.txt") == "old-fat"
        del ff, fh2; gc.collect()
        check("ux import_tree FAT symlink overwrite keeps old data", okfat and kept,
              f"err_ok={okfat} kept={kept}")

        # overwrite can replace an empty directory, but refuses non-empty with an actionable hint
        rh = os.path.join(tmp, "replhost")
        os.makedirs(rh)
        with open(os.path.join(rh, "empty_dir"), "wb") as f:
            f.write(b"now-a-file")
        rh2 = os.path.join(tmp, "replhost2")
        os.makedirs(rh2)
        with open(os.path.join(rh2, "nonempty_dir"), "wb") as f:
            f.write(b"still-blocked")
        eimg = os.path.join(tmp, "uxrep.img")
        q.mkfs(eimg, "ext4", size=16 << 20)
        eh = q.open(eimg, writable=True)
        ef = eh.filesystem()
        ef.mkdir("/empty_dir")
        ef.mkdir("/nonempty_dir")
        ef.write_text("/nonempty_dir/child", "c")
        ef.set_meta("/nonempty_dir", 0o705, None)
        del ef, eh; gc.collect()
        c, out = cli("import-tree", eimg + ":/", rh, "--overwrite")
        h3 = q.open(eimg).filesystem()
        okrep = c == 0 and h3.exists("/empty_dir") and not h3.stat("/empty_dir").is_dir and h3.read_text("/empty_dir") == "now-a-file"
        del h3; gc.collect()
        check("ux import_tree overwrite replaces empty dir", okrep, out.strip()[:160])
        c, out = cli("import-tree", eimg + ":/", rh2, "--overwrite")
        h3 = q.open(eimg).filesystem()
        stne = h3.stat("/nonempty_dir")
        blocked = stne.is_dir and h3.read_text("/nonempty_dir/child") == "c" and (stne.mode & 0o7777) == 0o705
        okhint = "cannot replace non-empty directory" in out and "remove its children first" in out
        del h3; gc.collect()
        check("ux import_tree overwrite refuses non-empty dir with hint", c != 0 and blocked and okhint, out.strip()[:160])

        # overwrite merging into existing dir preserves that dir's mode
        oh = os.path.join(tmp, "overmeta")
        os.makedirs(os.path.join(oh, "sub"))
        with open(os.path.join(oh, "sub", "new.txt"), "wb") as f:
            f.write(b"n")
        os.chmod(os.path.join(oh, "sub"), 0o750)
        efh = q.open(eimg, writable=True)
        eff = efh.filesystem()
        eff.mkdir("/ometa")
        eff.mkdir("/ometa/sub")
        eff.set_meta("/ometa/sub", 0o700, 1700000000)
        eff.import_tree(oh, "/ometa", overwrite=True)
        om = eff.stat("/ometa/sub").mode & 0o7777
        del eff, efh; gc.collect()
        check("ux import_tree overwrite preserves existing dir mode", om == 0o700, oct(om))

        try:
            ex = q.open(eimg, writable=True)
            xf = ex.filesystem()
            try:
                xf.import_tree(oh, "/ometa", overwrite=True, skip_existing=True)
                okv = False
            except ValueError as e:
                okv = "overwrite=True" in str(e) and "skip_existing=True" in str(e)
            del xf, ex; gc.collect()
        except Exception:
            okv = False
        check("ux import_tree API mutually exclusive raises ValueError", okv)

        # --json probe on both CLIs
        c, out = cli("--json", "probe", img)
        try:
            pj = _json.loads(out)
            okpj = c == 0 and isinstance(pj, list) and len(pj) >= 1 and all("format" in x and "confidence" in x for x in pj)
        except Exception:
            okpj = False
        check("ux pycli --json probe gives JSON", okpj, out.strip()[:140])
        c, out = rcli("--json", "probe", img)
        try:
            rj = _json.loads(out)
            okrj = c == 0 and isinstance(rj, list) and len(rj) >= 1 and all("format" in x and "confidence" in x for x in rj)
        except Exception:
            okrj = False
        check("ux rust --json probe gives JSON", okrj, out.strip()[:140])
        c, out = rcli("import-tree", img + ":/mx", mh, "--overwrite", "--skip-existing")
        check("ux rust import-tree flags mutually exclusive exit 2",
              c == 2 and "mutually exclusive" in out, f"c={c} {out.strip()[:120]}")
        c, out = rcli("mkdir", img, "/z", "--skip-existing")
        check("ux rust --skip-existing rejected on mkdir",
              c == 2 and "only supported by import-tree" in out, f"c={c} {out.strip()[:120]}")
        c, out = cli("put", img, src, "//norm3.txt")
        fs2 = q.open(img).filesystem()
        oknorm3 = "image:/norm3.txt" in out and fs2.exists("/norm3.txt")
        del fs2; gc.collect()
        check("ux pycli put normalizes leading //", c == 0 and oknorm3, out.strip()[:140])
        c, out = rcli("ls", img, "/empty")
        c, out = rcli("ls", "--format", "raw", img, "/")
        check("ux rust global option after subcommand", c == 0 and "/f" in out, out.strip()[:100])
    finally:
        shutil.rmtree(tmp, ignore_errors=True)

def t_cli_bin():
    """The cargo binary must behave like the wheel CLI: same path forms, same
    --version, same --json and --mode handling.  Skipped when src/bin was never
    built (pip users only get the wheel)."""
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    binp = os.path.join(root, "target", "release", "qemu-fs")
    if not os.path.exists(binp):
        print("  SKIP cli_bin (target/release/qemu-fs not built)")
        return
    print("cli (cargo binary)")
    import json as _json
    import shutil as _sh
    import tempfile

    tmp = tempfile.mkdtemp(prefix="qfsbin")
    img = os.path.join(tmp, "t.img")
    _sh.copyfile(os.path.join(IMG, "ext4.img"), img)
    try:
        def cli(*a):
            return _run([binp, *a], rc=True)

        c, out = cli("--version")
        check("bin --version", c == 0 and q.version() in out, out.strip())
        c1, a = cli("ls", img, "/")
        c2, b = cli("ls", img + ":/")
        check("bin two path forms agree", c1 == 0 and a == b and "/hello.txt" in a, a[:60])
        c, out = cli("stat", img, "/hello.txt")
        check("bin stat two args", c == 0 and "nlink: 1" in out, out.strip()[:70])
        c, out = cli("link", img + ":/hello.txt", "/h2")
        check("bin link", c == 0, out.strip())
        c, out = cli("stat", "--json", img + ":/h2")
        try:
            d = _json.loads(out)
            ok = d["nlink"] == 2 and isinstance(d["mode"], int) and isinstance(d["size"], int)
        except Exception:
            ok = False
        check("bin stat --json typed", ok, out.strip()[:90])
        c, out = cli("mkdir", "--mode", "700", img + ":/d700")
        check("bin mkdir --mode", c == 0, out.strip())
        c, out = cli("stat", img + ":/d700")
        check("bin mkdir mode applied", "mode:  0700" in out, out.strip()[:80])
        c, out = cli("put", img + ":/p1", "/dev/null")
        check("bin put dest-first form", c == 0, out.strip())
        c, out = cli("rm", img, "/p1")
        check("bin rm two args", c == 0, out.strip())
        c, out = cli("xattr", img + ":/nope")
        check("bin xattr missing path errors", c != 0, out.strip()[:60])
        c, out = cli("symlink", img + ":/sym", "hello.txt")
        check("bin symlink", c == 0, out.strip())
        c, out = cli("readlink", img + ":/sym")
        check("bin readlink", c == 0 and out.strip() == "hello.txt", out.strip())
        c, out = cli("rename", img + ":/sym", "/sym2")
        check("bin rename", c == 0 and q.open(img).filesystem().stat("/sym2").is_symlink, out.strip())
        c, out = cli("put", img + ":/tr.txt", "/dev/null")
        _sh.copyfile(os.path.join(IMG, "ext4.img"), os.path.join(tmp, "src.bin"))
        with open(os.path.join(tmp, "src.bin"), "wb") as f:
            f.write(b"abcdefgh")
        c, out = cli("put", img + ":/tr.txt", os.path.join(tmp, "src.bin"))
        c, out = cli("truncate", img + ":/tr.txt", "3")
        check("bin truncate", c == 0 and q.open(img).filesystem().read_file("/tr.txt") == b"abc", out.strip())
        c, out = cli("chmod", img + ":/tr.txt", "600")
        check("bin chmod", c == 0 and q.open(img).filesystem().stat("/tr.txt").mode & 0o7777 == 0o600, out.strip())
        lvmfs = os.path.join(tmp, "lvmfs.img")
        _build_lvm_fs(lvmfs)
        c, out = cli("lvs", lvmfs)
        check("bin lvs", c == 0 and "vgfs/root" in out, out.strip()[:90])
        c, out = cli("lvs", "--json", lvmfs)
        try:
            jv = _json.loads(out)
            ok_lvs = len(jv) == 1 and isinstance(jv[0]["status"], list) and jv[0]["available"] is True
        except Exception:
            ok_lvs = False
        check("bin lvs --json", ok_lvs, out.strip()[:120])
        c, out = cli("fsinfo", "--lv", "root", lvmfs)
        check("bin --lv fsinfo", c == 0 and "kind: ext4" in out, out.strip()[:100])
        c, out = cli("ls", "--lv", "nope", lvmfs, "/")
        check("bin --lv missing errors", c != 0 and "not found" in out, out.strip()[:90])
    finally:
        _sh.rmtree(tmp, ignore_errors=True)


def t_split_packages():
    """The CLI is a separate distribution (qemu-fs-cli) that depends on qemu-fs;
    the library wheel must not ship a CLI module or a console script."""
    print("packaging split")
    import importlib.metadata as im

    try:
        from qemu_fs_cli import cli as _c
        check("qemu_fs_cli imports", callable(_c.main))
    except Exception as e:
        check("qemu_fs_cli imports", False, str(e))
    try:
        import qemu_fs.cli  # noqa: F401
        no_cli = False
    except ImportError:
        no_cli = True
    check("qemu_fs has no cli module", no_cli)
    dist_ep = [ep.name for ep in im.distribution("qemu-fs").entry_points
               if ep.group == "console_scripts"]
    check("qemu-fs distribution has no console script", "qemu-fs" not in dist_ep, str(dist_ep))
    scripts = {ep.name for ep in im.distribution("qemu-fs-cli").entry_points
               if ep.group == "console_scripts"}
    check("qemu-fs-cli provides qemu-fs script", "qemu-fs" in scripts, str(scripts))
    check("qemu-fs-cli provides qemu-fs-cli alias", "qemu-fs-cli" in scripts, str(scripts))
    req = [r for r in (im.requires("qemu-fs-cli") or []) if r.lower().startswith("qemu-fs")]
    check("qemu-fs-cli depends on qemu-fs", bool(req), str(req))
    c, out = _run([sys.executable, "-m", "qemu_fs"], rc=True)
    check("python -m qemu_fs points to qemu-fs-cli",
          c != 0 and "qemu-fs-cli" in out and "qemu_fs_cli" in out, out.strip()[:120])


def _which_or_sbin(name):
    w = _which(name)
    if w:
        return w
    for d in ("/usr/sbin", "/sbin", "/usr/bin"):
        cand = os.path.join(d, name)
        if os.path.exists(cand):
            return cand
    return None


def t_ext4_sparse_truncate_171():
    """1.7.1 P1-1: truncating a sparse file must keep holes at their logical
    positions (not shift later extents down into the hole)."""
    print("ext4 sparse truncate regression (1.7.1)")
    mk = _which_or_sbin("mkfs.ext4")
    dbg = _which_or_sbin("debugfs")
    fsck = _which_or_sbin("e2fsck")
    if not mk or not dbg:
        print("  SKIP ext4 sparse truncate (no mkfs.ext4/debugfs)")
        return
    td = tempfile.mkdtemp(prefix="qfs_171_sparse_")
    try:
        img = os.path.join(td, "sparse.img")
        with open(img, "wb") as f:
            f.truncate(32 << 20)
        rc, out = _run([mk, "-q", "-F", img])
        check("171 sparse mkfs", rc == 0, out[-120:])
        fs = q.open(img, writable=True).filesystem()
        fs.write_file("/sparse.bin", b"A" * 4096 + b"X" * 32768 + b"B" * 4096)
        fs = None
        gc.collect()
        rc, out = _run([dbg, "-w", "-R", "punch /sparse.bin 1 8", img])
        check("171 sparse debugfs punch", rc == 0, out[-120:])
        fs = q.open(img).filesystem()
        d0 = fs.read_file("/sparse.bin")
        check("171 sparse hole before truncate",
              len(d0) == 40960 and d0[:4096] == b"A" * 4096 and
              d0[4096:9 * 4096] == b"\0" * (8 * 4096) and
              d0[9 * 4096:] == b"B" * 4096, str(len(d0)))
        fs = None
        gc.collect()
        fs = q.open(img, writable=True).filesystem()
        fs.truncate("/sparse.bin", 9 * 4096 + 2048)
        fs = None
        gc.collect()
        fs = q.open(img).filesystem()
        d = fs.read_file("/sparse.bin")
        fs = None
        gc.collect()
        check("171 sparse truncate size", len(d) == 9 * 4096 + 2048, str(len(d)))
        check("171 sparse truncate block0 kept", d[:4096] == b"A" * 4096)
        check("171 sparse truncate hole stays at 1..8",
              d[4096:9 * 4096] == b"\0" * (8 * 4096))
        check("171 sparse truncate block9 kept",
              d[9 * 4096:] == b"B" * 2048)
        # Growing back must not expose the stale tail of the partial block.
        fs = q.open(img, writable=True).filesystem()
        fs.truncate("/sparse.bin", 10 * 4096)
        fs = None
        gc.collect()
        fs = q.open(img).filesystem()
        d2 = fs.read_file("/sparse.bin")
        fs = None
        gc.collect()
        check("171 sparse truncate partial tail zeroed",
              len(d2) == 10 * 4096 and d2[:9 * 4096] == d[:9 * 4096] and
              d2[9 * 4096:9 * 4096 + 2048] == b"B" * 2048 and
              d2[9 * 4096 + 2048:] == b"\0" * 2048)
        if fsck:
            rc, out = _run([fsck, "-fn", img])
            check("171 sparse truncate e2fsck clean", rc == 0, out[-200:])
    finally:
        shutil.rmtree(td, ignore_errors=True)


def t_path_parent_validation_171():
    """1.7.1 P1-2: non-directory parents and '.'/'..' leaf names must be
    rejected before any write (no panic, no image mutation)."""
    print("path validation regression (1.7.1)")
    td = tempfile.mkdtemp(prefix="qfs_171_paths_")
    try:
        ext_src = os.path.join(IMG, "ext4.img")
        for op in ("rename", "create", "mkdir", "symlink", "link"):
            if not os.path.exists(ext_src):
                break
            work = os.path.join(td, f"ext_{op}.img")
            shutil.copyfile(ext_src, work)
            fs = q.open(work, writable=True).filesystem()
            fs.write_file("/probe", b"12345")
            fs.write_file("/src.txt", b"src")
            fs = None
            gc.collect()
            before = open(work, "rb").read()
            fs = q.open(work, writable=True).filesystem()
            ok = False
            detail = ""
            try:
                if op == "rename":
                    fs.rename("/src.txt", "/probe/child")
                elif op == "create":
                    fs.write_file("/probe/child", b"x")
                elif op == "mkdir":
                    fs.mkdir("/probe/child")
                elif op == "symlink":
                    fs.symlink("/probe/child", "target")
                elif op == "link":
                    fs.link("/src.txt", "/probe/child")
            except (RuntimeError, OSError) as e:
                ok = "not a directory" in str(e)
                detail = str(e)[:100]
            except BaseException as e:
                detail = f"{type(e).__name__}: {e}"[:100]
            fs = None
            gc.collect()
            check(f"171 ext4 {op} parent-file rejected", ok, detail)
            check(f"171 ext4 {op} parent-file image unchanged",
                  open(work, "rb").read() == before)

        # '.' and '..' leaf names are rejected and leave the bytes untouched.
        if os.path.exists(ext_src):
            for leaf in (".", ".."):
                work = os.path.join(td, f"ext_dot{'_dot' if leaf == '.' else '_dotdot'}.img")
                shutil.copyfile(ext_src, work)
                fs = q.open(work, writable=True).filesystem()
                fs.mkdir("/x")
                fs.write_file("/src", b"s")
                fs = None
                gc.collect()
                before = open(work, "rb").read()
                fs = q.open(work, writable=True).filesystem()
                errs = []
                for label, fn in (
                    ("rename", lambda: fs.rename("/src", "/x/" + leaf)),
                    ("create", lambda: fs.write_file("/x/" + leaf, b"z")),
                    ("mkdir", lambda: fs.mkdir("/x/" + leaf)),
                ):
                    try:
                        fn()
                        errs.append(label + ":no-error")
                    except (RuntimeError, OSError):
                        pass
                    except BaseException as e:
                        errs.append(label + ":" + type(e).__name__)
                fs = None
                gc.collect()
                check(f"171 ext4 leaf {leaf!r} rejected", not errs, ",".join(errs))
                check(f"171 ext4 leaf {leaf!r} image unchanged",
                      open(work, "rb").read() == before)

        # ext4: destination inside the moved directory must not be deleted
        # before the move-into-itself check rejects the rename.
        if os.path.exists(ext_src):
            work = os.path.join(td, "ext_subtree.img")
            shutil.copyfile(ext_src, work)
            fs = q.open(work, writable=True).filesystem()
            fs.mkdir("/a")
            fs.mkdir("/a/empty")
            fs.write_file("/a/keep", b"k")
            fs = None
            gc.collect()
            fs = q.open(work, writable=True).filesystem()
            rejected = False
            try:
                fs.rename("/a", "/a/empty")
            except (RuntimeError, OSError) as e:
                rejected = "itself" in str(e)
            check("171 ext4 move-into-itself rejected", rejected)
            check("171 ext4 move-into-itself keeps dst",
                  fs.exists("/a/empty") and fs.read_file("/a/keep") == b"k")
            fs = None
            gc.collect()
            fsck = _which_or_sbin("e2fsck")
            if fsck:
                rc, out = _run([fsck, "-fn", work])
                check("171 ext4 move-into-itself e2fsck clean", rc == 0, out[-160:])

        nt_src = os.path.join(IMG, "ntfs.img")
        if os.path.exists(nt_src):
            work = os.path.join(td, "ntfs_parent.img")
            shutil.copyfile(nt_src, work)
            fs = q.open(work, writable=True).filesystem()
            fs.create("/probe", b"12345")
            fs.create("/src.txt", b"src")
            fs = None
            gc.collect()
            before = open(work, "rb").read()
            fs = q.open(work, writable=True).filesystem()
            ok = False
            try:
                fs.rename("/src.txt", "/probe/child")
            except (RuntimeError, OSError) as e:
                ok = "not a directory" in str(e)
            fs = None
            gc.collect()
            check("171 ntfs rename under file rejected", ok)
            check("171 ntfs rename under file image unchanged",
                  open(work, "rb").read() == before)
            for leaf in (".", ".."):
                work = os.path.join(td, "ntfs_dot.img")
                shutil.copyfile(nt_src, work)
                fs = q.open(work, writable=True).filesystem()
                fs.mkdir("/x")
                fs = None
                gc.collect()
                before = open(work, "rb").read()
                fs = q.open(work, writable=True).filesystem()
                ok = False
                try:
                    fs.rename("/hello.txt", "/x/" + leaf)
                except (RuntimeError, OSError):
                    ok = True
                fs = None
                gc.collect()
                check(f"171 ntfs leaf {leaf!r} rejected", ok)
                check(f"171 ntfs leaf {leaf!r} image unchanged",
                      open(work, "rb").read() == before)
    finally:
        shutil.rmtree(td, ignore_errors=True)


def _ntfs_tool(name):
    w = _which(name)
    if w:
        return w
    base = os.environ.get("NTFS_TOOLS")
    if base:
        for rel in (name, os.path.join("ntfsprogs", name), os.path.join("bin", name), os.path.join("sbin", name)):
            cand = os.path.join(base, rel)
            if os.path.exists(cand):
                return cand
    return None


def _ntfs_tool_env(tool):
    env = os.environ.copy()
    # NTFS_TOOLS may point at a source/install tree whose shared library is
    # under libntfs-3g/.libs (build tree) or lib (installed tree).
    base = os.environ.get("NTFS_TOOLS")
    roots = []
    if base:
        roots.append(os.path.dirname(os.path.dirname(tool)))
        roots.append(base)
    for root in roots:
        for sub in (os.path.join("libntfs-3g", ".libs"), "lib", "lib64"):
            d = os.path.join(root, sub)
            if os.path.isdir(d):
                env["LD_LIBRARY_PATH"] = d + (":" + env["LD_LIBRARY_PATH"] if env.get("LD_LIBRARY_PATH") else "")
                return env
    return env


def t_ntfs_64k_171():
    """1.7.1: 64 KiB clusters with 4 KiB index blocks (index_block_size <
    cluster_size): multi-leaf directory rebuilds must use 4 KiB blocks and
    sector-based INDX VCNs, and the result must pass ntfs-3g ntfsfix."""
    print("ntfs 64K cluster / 4K index block (1.7.1)")
    mk = _ntfs_tool("mkntfs")
    nfix = _ntfs_tool("ntfsfix")
    if not mk:
        print("  SKIP ntfs 64k (no mkntfs)")
        return
    td = tempfile.mkdtemp(prefix="qfs_171_ntfs64k_")
    try:
        img = os.path.join(td, "ntfs64k.img")
        with open(img, "wb") as f:
            f.seek((1 << 30) - 1)
            f.write(b"\0")
        rc, out = _run([mk, "-F", "-Q", "-s", "512", "-c", "65536", "-L", "QFS64K", img])
        check("171 ntfs 64k mkntfs", rc == 0, out[-160:])
        if rc != 0:
            return
        fs = q.open(img, writable=True).filesystem()
        fs.mkdir("/big")
        for i in range(40):
            fs.create(f"/big/name_{i:04d}_longname.txt", f"payload {i}".encode())
        names = [e.name for e in fs.ls("/big")]
        check("171 ntfs 64k multi-leaf create", len(names) == 40, str(len(names)))
        fs.rename("/big/name_0010_longname.txt", "/big/RENAMED.txt")
        fs.remove("/big/name_0020_longname.txt")
        fs.mkdir("/Case64")
        fs.create("/Case64/a.txt", b"a")
        fs.rename("/Case64", "/CASE64")
        check("171 ntfs 64k rename/remove/case",
              fs.read_text("/big/RENAMED.txt") == "payload 10" and
              not fs.exists("/big/name_0020_longname.txt") and
              fs.read_text("/CASE64/a.txt") == "a")
        fs = None
        gc.collect()
        # Reopen read-only and check persisted entries.
        fs = q.open(img).filesystem()
        check("171 ntfs 64k reopen", len(fs.ls("/big")) == 39 and
              fs.read_text("/big/name_0039_longname.txt") == "payload 39")
        fs = None
        gc.collect()
        if nfix:
            env = _ntfs_tool_env(nfix)
            p = subprocess.run([nfix, "-n", img], capture_output=True, text=True, env=env)
            check("171 ntfs 64k ntfsfix clean",
                  p.returncode == 0 and "processed successfully" in (p.stdout + p.stderr).lower(),
                  (p.stdout + p.stderr)[-240:])
        else:
            print("  SKIP ntfs 64k ntfsfix (no ntfsfix)")
    finally:
        shutil.rmtree(td, ignore_errors=True)


def t_ntfs_171():
    """1.7.1 P2: NTFS case-only rename, UTF-16/$UpCase collation, non-BMP
    surrogate handling, and hard-link delete/rename safety."""
    print("ntfs 1.7.1 fixes")
    src = os.path.join(IMG, "ntfs.img")
    if not os.path.exists(src):
        print("  SKIP ntfs 1.7.1 (no image)")
        return
    td = tempfile.mkdtemp(prefix="qfs_171_ntfs_")
    try:
        work = os.path.join(td, "ntfs.img")
        shutil.copyfile(src, work)
        fs = q.open(work, writable=True).filesystem()
        fs.create("/Case.txt", b"case payload")
        fs.rename("/Case.txt", "/CASE.TXT")
        names = [e.name for e in fs.ls("/")]
        check("171 ntfs case-only rename updates name",
              "CASE.TXT" in names and "Case.txt" not in names, str(names[-12:]))
        check("171 ntfs case-only rename content",
              fs.read_text("/CASE.TXT") == "case payload")
        # same-directory case-only rename of a directory
        fs.mkdir("/caseDir")
        fs.create("/caseDir/inside.txt", b"inside")
        fs.rename("/caseDir", "/CASEDIR")
        names = [e.name for e in fs.ls("/")]
        check("171 ntfs dir case-only rename updates name",
              "CASEDIR" in names and "caseDir" not in names)
        check("171 ntfs dir case-only rename child readable",
              fs.read_text("/casedir/INSIDE.TXT") == "inside")

        # non-BMP names (surrogate pairs) and 1:1 upcase collisions
        payloads = {
            "straße.txt": b"s",
            "strasse.txt": b"ss",
            "😀emoji.txt": b"emoji",
            "\ue000pua.txt": b"pua",
        }
        for name, data in payloads.items():
            fs.create("/" + name, data)
        fs.mkdir("/sub")
        fs.rename("/😀emoji.txt", "/sub/😀EMOJI.TXT")
        fs.rename("/straße.txt", "/sub/straße.TXT")
        check("171 ntfs non-BMP rename", fs.read_file("/sub/😀EMOJI.TXT") == b"emoji")
        check("171 ntfs sharp-s rename", fs.read_file("/sub/straße.TXT") == b"s")
        check("171 ntfs sharp-s not merged",
              fs.read_file("/strasse.txt") == b"ss" and
              fs.read_file("/\ue000pua.txt") == b"pua")
        fs = None
        gc.collect()
        # Reopen read-only to ensure directory entries and names persist.
        fs = q.open(work).filesystem()
        check("171 ntfs reopen names",
              fs.read_file("/CASE.TXT") == b"case payload" and
              fs.read_file("/sub/😀EMOJI.TXT") == b"emoji" and
              fs.read_file("/casedir/inside.txt") == b"inside")
        fs = None
        gc.collect()

        # Hard links on the fixture are now fully writable: each operation
        # targets one link and the shared data survives until the last link.
        hl_src = os.path.join(IMG, "ntfs_hardlink.img")
        if os.path.exists(hl_src):
            hw = os.path.join(td, "hl.img")
            shutil.copyfile(hl_src, hw)
            fs = q.open(hw, writable=True).filesystem()
            fs.remove("/link2.txt")
            check("171 ntfs hardlink remove one link",
                  not fs.exists("/link2.txt") and
                  fs.read_file("/link1.txt") == b"hardlink-data" and
                  fs.stat("/link1.txt").nlink == 1)
            fs.link("/link1.txt", "/link2.txt")
            fs.rename("/link2.txt", "/link3.txt")
            check("171 ntfs hardlink rename one link",
                  fs.read_file("/link1.txt") == b"hardlink-data" and
                  fs.read_file("/link3.txt") == b"hardlink-data" and
                  fs.stat("/link1.txt").nlink == 2)
            fs.create("/link3.txt", b"new shared")
            check("171 ntfs hardlink overwrite shares data",
                  fs.read_file("/link1.txt") == b"new shared" and
                  fs.read_file("/link3.txt") == b"new shared")
            fs.remove("/link3.txt")
            check("171 ntfs hardlink last link survives",
                  fs.read_file("/link1.txt") == b"new shared" and
                  not fs.exists("/link3.txt"))
            fs = None
            gc.collect()
            fs = q.open(hw).filesystem()
            check("171 ntfs hardlink reopen",
                  fs.read_file("/link1.txt") == b"new shared" and
                  fs.stat("/link1.txt").nlink == 1)
            fs = None
            gc.collect()
        else:
            print("  SKIP ntfs hardlink delete (no ntfs_hardlink.img fixture)")
    finally:
        shutil.rmtree(td, ignore_errors=True)


class _NtfsRaw:
    """Minimal independent NTFS reader used to inspect raw directory indexes."""

    def __init__(self, path):
        with open(path, "rb") as f:
            self.d = f.read()
        d = self.d
        self.bps = struct.unpack_from("<H", d, 0x0b)[0]
        self.cs = self.bps * d[0x0d]
        rs_b = struct.unpack_from("<b", d, 0x40)[0]
        self.rs = (1 << (-rs_b)) if rs_b < 0 else rs_b * self.cs
        mft_lcn = struct.unpack_from("<Q", d, 0x30)[0]
        raw0 = self._fixup(d[mft_lcn * self.cs:mft_lcn * self.cs + self.rs], self.bps)
        attrs0 = self._attrs(raw0)
        mft = next(a for a in attrs0 if a["kind"] == 0x80 and a["name"] == "")
        self.mft_runs = mft["runs"] if mft["nonres"] else None
        self.mft_data = None if mft["nonres"] else mft["value"]
        rec10 = self.record(10)
        up = next(a for a in rec10["attrs"] if a["kind"] == 0x80 and a["name"] == "")
        up = self._read_runs(up["runs"], 0, up["real_size"]) if up["nonres"] else up["value"]
        self.upcase = struct.unpack_from("<65536H", up, 0)

    def _fixup(self, buf, sector):
        b = bytearray(buf)
        if len(b) >= 8 and b[:4] in (b"FILE", b"INDX"):
            usa_off, usa_cnt = struct.unpack_from("<HH", b, 4)
            for i in range(1, usa_cnt):
                end = i * sector
                if end > len(b) or usa_off + i * 2 + 2 > len(b):
                    break
                b[end - 2:end] = b[usa_off + i * 2:usa_off + i * 2 + 2]
        return bytes(b)

    @staticmethod
    def _parse_runs(b):
        runs = []
        p = 0
        lcn = 0
        while p < len(b):
            h = b[p]
            p += 1
            if h == 0:
                break
            nlen, olen = h & 0x0f, h >> 4
            if nlen == 0 or p + nlen + olen > len(b):
                break
            length = int.from_bytes(b[p:p + nlen], "little")
            p += nlen
            if olen == 0:
                runs.append((None, length))
            else:
                lcn += int.from_bytes(b[p:p + olen], "little", signed=True)
                p += olen
                runs.append((lcn, length))
        return runs

    def _attrs(self, raw):
        out = []
        pos = struct.unpack_from("<H", raw, 20)[0]
        used = min(len(raw), struct.unpack_from("<I", raw, 24)[0])
        while pos + 8 <= used:
            kind, length = struct.unpack_from("<II", raw, pos)
            if kind == 0xffffffff or length < 24 or pos + length > len(raw):
                break
            nonres = raw[pos + 8]
            nlen, noff = raw[pos + 9], struct.unpack_from("<H", raw, pos + 10)[0]
            name = raw[pos + noff:pos + noff + nlen * 2].decode("utf-16le", "replace") if nlen else ""
            a = {"kind": kind, "name": name, "nonres": bool(nonres)}
            if nonres:
                run_off = struct.unpack_from("<H", raw, pos + 0x20)[0]
                a["real_size"] = struct.unpack_from("<Q", raw, pos + 0x30)[0]
                a["runs"] = self._parse_runs(raw[pos + run_off:pos + length])
                a["value"] = None
            else:
                vlen, voff = struct.unpack_from("<I", raw, pos + 16)[0], struct.unpack_from("<H", raw, pos + 20)[0]
                a["value"] = raw[pos + voff:pos + voff + vlen]
                a["runs"] = []
                a["real_size"] = vlen
            out.append(a)
            pos = (pos + length + 7) & ~7
        return out

    def _read_runs(self, runs, off, size):
        out = bytearray()
        pos = 0
        for lcn, length in runs:
            n = length * self.cs
            start, end = pos, pos + n
            pos = end
            s, e = max(off, start), min(off + size, end)
            if e <= s:
                continue
            if lcn is None:
                out.extend(b"\0" * (e - s))
            else:
                out.extend(self.d[lcn * self.cs + (s - start):lcn * self.cs + (e - start)])
            if len(out) >= size:
                break
        return bytes(out[:size])

    def _mft_bytes(self, number):
        off = number * self.rs
        if self.mft_runs is not None:
            return self._read_runs(self.mft_runs, off, self.rs)
        return self.mft_data[off:off + self.rs]

    def record(self, number):
        raw = self._fixup(self._mft_bytes(number), self.bps)
        flags = struct.unpack_from("<H", raw, 22)[0]
        return {"flags": flags, "attrs": self._attrs(raw)}

    @staticmethod
    def _index_pairs(value, hdr_off):
        if len(value) < hdr_off + 16:
            return []
        entry_off, idx_len = struct.unpack_from("<II", value, hdr_off)
        pos = hdr_off + entry_off
        end = min(len(value), hdr_off + idx_len)
        out = []
        while pos + 16 <= end:
            fr, elen, klen, fl = struct.unpack_from("<QHHH", value, pos)
            if elen < 16 or pos + elen > len(value):
                break
            if fl & 2:
                break
            key = value[pos + 16:pos + 16 + klen]
            if len(key) >= 66:
                out.append((fr, key))
            pos += elen
        return out

    def pairs(self, number):
        rec = self.record(number)
        out = []
        root = next((a for a in rec["attrs"] if a["kind"] == 0x90), None)
        if root is not None:
            out += self._index_pairs(root["value"], 16)
        alloc = next((a for a in rec["attrs"] if a["kind"] == 0xa0), None)
        if alloc is not None and root is not None:
            bs = struct.unpack_from("<I", root["value"], 8)[0]
            if alloc["nonres"]:
                total = sum((l or 0) * self.cs for l, _ in alloc["runs"])
                data = self._read_runs(alloc["runs"], 0, max(total, alloc["real_size"]))
            else:
                data = alloc["value"]
            for off in range(0, len(data) - bs + 1, bs):
                blk = self._fixup(data[off:off + bs], self.bps)
                if blk[:4] == b"INDX":
                    out += self._index_pairs(blk, 0x18)
        return out

    def _units(self, key):
        nl = key[64]
        raw = key[66:66 + nl * 2]
        return struct.unpack("<%dH" % nl, raw)

    def names(self, number):
        out = []
        for fr, key in self.pairs(number):
            nl, ns = key[64], key[65]
            if ns != 2 and nl:
                out.append((key[66:66 + nl * 2].decode("utf-16le", "replace"), fr))
        return out

    def lookup(self, parent, name):
        want = struct.unpack("<%dH" % (len(name.encode("utf-16le")) // 2), name.encode("utf-16le"))
        wup = tuple(self.upcase[u] for u in want)
        for fr, key in self.pairs(parent):
            units = self._units(key)
            if len(units) == len(want) and tuple(self.upcase[u] for u in units) == wup:
                return fr & 0x0000ffffffffffff
        return None

    def sort_names(self, names):
        def k(name):
            u = struct.unpack("<%dH" % (len(name.encode("utf-16le")) // 2), name.encode("utf-16le"))
            return tuple(self.upcase[x] for x in u), len(u), u
        return sorted(names, key=k)


def t_ntfs_172():
    """1.7.2: resident $INDEX_ROOT and the first spilled INDX block must be
    sorted with the volume's $UpCase collation at insertion time."""
    print("ntfs resident/INDX collation (1.7.2)")
    src = os.path.join(IMG, "ntfs.img")
    if not os.path.exists(src):
        print("  SKIP ntfs 1.7.2 (no image)")
        return
    td = tempfile.mkdtemp(prefix="qfs_172_ntfs_")
    try:
        work = os.path.join(td, "ntfs.img")
        shutil.copyfile(src, work)
        special = ["straße", "strasse", "😀emoji"]
        # The 5th entry fills the resident index and spills to the first INDX
        # block; stop there so no later rebuild can silently repair the order.
        spill = special + ["a00_longname.txt", "a01_longname.txt"]
        fs = q.open(work, writable=True).filesystem()
        fs.mkdir("/t")
        for n in special:
            fs.create("/t/" + n, n.encode())
        fs.mkdir("/spill")
        for n in spill:
            fs.create("/spill/" + n, b"x")
        check("172 ntfs special names readable",
              all(fs.read_file("/t/" + n) == n.encode() for n in special))
        check("172 ntfs spill listing count", len(fs.ls("/spill")) == len(spill),
              str(len(fs.ls("/spill"))))
        fs = None
        gc.collect()
        raw = _NtfsRaw(work)
        tno = raw.lookup(5, "t")
        sno = raw.lookup(5, "spill")
        check("172 ntfs found raw dirs", tno is not None and sno is not None)
        trec, srec = raw.record(tno), raw.record(sno)
        check("172 ntfs resident root stays resident",
              not any(a["kind"] == 0xa0 for a in trec["attrs"]))
        check("172 ntfs spill dir has INDEX_ALLOCATION",
              any(a["kind"] == 0xa0 for a in srec["attrs"]))
        want_t = raw.sort_names(special)
        want_s = raw.sort_names(spill)
        check("172 ntfs expected UpCase order",
              want_t == ["strasse", "straße", "😀emoji"], repr(want_t))
        tnames = [n for n, _ in raw.names(tno)]
        snames = [n for n, _ in raw.names(sno)]
        check("172 ntfs resident INDEX_ROOT raw order", tnames == want_t, repr(tnames))
        check("172 ntfs first INDX block raw order", snames == want_s, repr(snames))
        fs = q.open(work).filesystem()
        check("172 ntfs reopen reads",
              all(fs.read_file("/t/" + n) == n.encode() for n in special) and
              len(fs.ls("/spill")) == len(spill))
        fs = None
        gc.collect()
    finally:
        shutil.rmtree(td, ignore_errors=True)


def main():
    def run(fn, *a, **kw):
        """A fixture that needs qemu-img/mkfs/find is not a code failure:
        report it as a skip instead of a traceback."""
        try:
            fn(*a, **kw)
        except FileNotFoundError as e:
            print(f"  SKIP {fn.__name__} (missing fixture: {e.filename or e})")

    run(t_qcow2, os.path.join(IMG, "disk.qcow2"), 3)
    run(t_qcow2, os.path.join(IMG, "disk_v2.qcow2"), 2)
    run(t_qcow)
    run(t_vdi)
    run(t_vpc, os.path.join(IMG, "disk.vpc"), "vpc dynamic", False)
    run(t_vpc, os.path.join(IMG, "disk_fixed.vpc"), "vpc fixed", True)
    run(t_qed)
    run(t_bochs)
    run(t_cloop)
    run(t_vmdk)
    run(t_parallels)
    run(t_dmg)
    run(t_vhdx)
    run(t_extl2)
    run(t_vmdk_stream)
    run(t_dmg_zlib)
    run(t_gpt_no_mbr)
    run(t_backing)
    run(t_qcow2_backing_escape)
    run(t_fat32)
    run(t_ext4)
    run(t_partitions, os.path.join(IMG, "mbr_ext4.img"), "mbr", "mbr")
    run(t_partitions, os.path.join(IMG, "gpt_ext4.img"), "gpt", "gpt")
    run(t_probe)
    run(t_ntfs)
    run(t_erofs)
    run(t_erofs_write)
    run(t_iso9660)
    run(t_erofs_iso_regressions)
    run(t_erofs_chunk)
    run(t_writable_guard)
    run(t_qcow2_write)
    run(t_qcow2_snapshot_l2)
    run(t_qcow2_snapshot_multi)
    run(t_qcow2_sparse_l1)
    run(t_qcow2_cross_refblock)
    run(t_qcow2_multi_l1)
    run(t_erofs_compressed)
    run(t_erofs_compressed_full)
    run(t_erofs_lz4_no0pad)
    run(t_erofs_lz4_no0pad_over)
    run(t_erofs_lz4_0pad_over)
    run(t_erofs_compact_14bit)
    run(t_erofs_extended)
    run(t_erofs_hardening)
    run(t_erofs_chunk_paths)
    run(t_erofs_nid64)
    run(t_erofs_alloc_limit)
    run(t_write_fat)
    run(t_write_ext4)
    run(t_write_ntfs)
    run(t_ext4_inline)
    run(t_write_ext4_dirs)
    run(t_write_ext4_htree)
    run(t_ext4_journal_replay)
    run(t_ext4_journal_valid_csum)
    run(t_ext4_journal_csum_gate)
    run(t_extract_traversal)
    run(t_extract_host_symlink)
    run(t_extract_no_overwrite)
    run(t_extract_image_symlink)
    run(t_extract_replace_host_symlink)
    run(t_extract_write_error_cleanup)
    run(t_extract_space_preflight)
    run(t_backup_lazy_sparse)
    run(t_mkfs_ext4)
    run(t_mkfs_ext4_groups)
    run(t_mkfs_fat)
    run(t_mkfs_force)
    run(t_mkfs_cross_format)
    run(t_mkfs_geometry)
    run(t_write_ext4_fragmented)
    run(t_ntfs_compressed_read)
    run(t_ntfs_lznt1)
    run(t_ntfs_ads)
    run(t_ext4_uninit_groups)
    run(t_ext4_hardlink_delete)
    run(t_ext4_xattr)
    run(t_ext4_xattr_api)
    run(t_ext4_link_api)
    run(t_ext4_xattr_lifecycle)
    run(t_ext4_xattr_backup_sb)
    run(t_stream_read)
    run(t_stream_write)
    run(t_ux_101)
    run(t_open_memory)
    run(t_squashfs)
    run(t_squashfs_xattr)
    run(t_exfat)
    run(t_lvm)
    run(t_android_sparse)
    run(t_android_super)
    run(t_ext4_rename_truncate)
    run(t_ext4_sparse_truncate_171)
    run(t_path_parent_validation_171)
    run(t_ntfs_171)
    run(t_ntfs_64k_171)
    run(t_ntfs_172)
    run(t_ntfs_180)
    run(t_ext4_sparse)
    run(t_squashfs_bigdir)
    run(t_qcow2_zero_cluster)
    run(t_fat12_subdir)
    run(t_fat_overwrite)
    run(t_ext4_uninit_flags)
    run(t_ext4_write_gates)
    run(t_fat_lfn_overwrite)
    run(t_fat_lfn_long)
    run(t_symlink_dotdot)
    run(t_ext4_name_limit)
    run(t_default_read_only)
    run(t_apfs)
    run(t_cli)
    run(t_cli_bin)
    run(t_split_packages)
    run(t_target_forms)
    run(t_write_rollback)
    run(t_errors)
    run(t_api_contract)
    print(f"\n{len(PASSED)} passed, {len(FAILED)} failed")
    if FAILED:
        print("failures:")
        for f in FAILED:
            print("  -", f)
        sys.exit(1)


def t_ntfs():
    print("ntfs")
    path = os.path.join(IMG, "ntfs.img")
    if not os.path.exists(path):
        print("  SKIP ntfs.img not built (needs mkntfs/ntfscp)")
        return
    img = q.open(path)
    fs = img.filesystem()
    check("ntfs detected", fs.kind_name == "ntfs", fs.kind_name)
    info = fs.info()
    check("ntfs cluster size", int(info["cluster_size"]) % 512 == 0, info["cluster_size"])
    check("ntfs mft record size", int(info["mft_record_size"]) >= 1024, info["mft_record_size"])
    root = fs.ls("/")
    names = [e.name for e in root]
    check("ntfs root lists files", "hello.txt" in names and "big.bin" in names, str(names[:6]))
    check("ntfs root big enough to need INDX", len(root) >= 80, str(len(root)))
    check("ntfs hello.txt", fs.read_text("/hello.txt").startswith("Hello from NTFS"))
    big = fs.read_file("/big.bin")
    check("ntfs big.bin size", len(big) == 300000, str(len(big)))
    check("ntfs big.bin sha", __import__("hashlib").sha256(big).hexdigest() == __import__("hashlib").sha256(pattern(300000, b"NTFSBIG")).hexdigest())
    check("ntfs nested text", fs.read_text("/n042.txt").startswith("file number 42"))
    st = fs.stat("/big.bin")
    check("ntfs stat size", st.size == 300000 and not st.is_dir, str(st.size))
    check("ntfs exists", fs.exists("/n007.txt") and not fs.exists("/nope.txt"))
    mb = os.path.join(IMG, "mbr_ntfs.img")
    if os.path.exists(mb):
        mi = q.open(mb)
        parts = mi.partitions()
        check("ntfs in mbr partition", len(parts) == 1, str(len(parts)))
        mfs = mi.filesystem()
        check("ntfs chain kind", mfs.kind_name == "ntfs", mfs.kind_name)
        check("ntfs chain read", mfs.read_text("/n011.txt").startswith("file number 11"))
    walked = fs.walk("/", 1)
    check("ntfs walk", any(e.path.endswith("hello.txt") for e in walked), str(len(walked)))


if __name__ == "__main__":
    main()
