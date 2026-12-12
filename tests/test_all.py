import shutil
import struct
import subprocess
#!/usr/bin/env python3
"""End-to-end tests for the qemu_fs Python module."""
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


def _run(argv):
    p = subprocess.run(argv, capture_output=True, text=True)
    return p.returncode, (p.stdout or "") + (p.stderr or "")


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
    expect_bytes("dmg zlib data", img.read(0, 16), b"DMGZLIB-")


def t_backing():
    img = q.open(os.path.join(IMG, "overlay.qcow2"))
    check("backing name", img.info()["details"]["backing_file"] == "base.qcow2")
    expect_bytes("backing read through", img.read(0, 16), b"BASEDATA-")
    expect_bytes("backing own cluster", img.read(65536, 16), b"OVERLAYD-")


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
    except RuntimeError:
        check("wrong format raises", True)
    try:
        q.open("/nonexistent/file.img")
        check("missing file raises", False)
    except RuntimeError:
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
        fs = q.open(work).filesystem()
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
        fs = q.open(work).filesystem()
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
        fs = q.open(work).filesystem()
        check("ntfs writable", fs.writable())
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
        wfs = q.open(work).filesystem()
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
        fs = q.open(work).filesystem()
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
        fs = q.open(work).filesystem()
        fs.mkdir("/idx")
        for i in range(150):
            fs.create(f"/idx/e{i:04d}_name.txt", b"z")
        rc, _ = _run(["e2fsck", "-fyD", work])
        fs = q.open(work).filesystem()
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

        fs = q.open(work).filesystem()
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
        fs = q.open(work).filesystem()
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



def t_extract_traversal():
    src = os.path.join(IMG, "ext4.img")
    if not os.path.exists(src):
        print("  SKIP extract traversal (no image)")
        return
    work = os.path.join(IMG, "_extract_trav.img")
    shutil.copyfile(src, work)
    out = os.path.join(IMG, "_extract_trav_out")
    try:
        fs = q.open(work).filesystem()
        fs.create("/evil", b"x")
        blob = bytearray(open(work, "rb").read())
        pat = b"\x04\x01evil"
        i = blob.find(pat)
        if i < 0:
            print("  SKIP extract traversal (dirent not found)")
            return
        blob[i:i + len(pat)] = b"\x07\x01../evil"
        open(work, "wb").write(blob)
        fs = q.open(work).filesystem()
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


def main():
    t_qcow2(os.path.join(IMG, "disk.qcow2"), 3)
    t_qcow2(os.path.join(IMG, "disk_v2.qcow2"), 2)
    t_qcow()
    t_vdi()
    t_vpc(os.path.join(IMG, "disk.vpc"), "vpc dynamic", False)
    t_vpc(os.path.join(IMG, "disk_fixed.vpc"), "vpc fixed", True)
    t_qed()
    t_bochs()
    t_cloop()
    t_vmdk()
    t_parallels()
    t_dmg()
    t_vhdx()
    t_extl2()
    t_vmdk_stream()
    t_dmg_zlib()
    t_backing()
    t_fat32()
    t_ext4()
    t_partitions(os.path.join(IMG, "mbr_ext4.img"), "mbr", "mbr")
    t_partitions(os.path.join(IMG, "gpt_ext4.img"), "gpt", "gpt")
    t_probe()
    t_ntfs()
    t_write_fat()
    t_write_ext4()
    t_write_ntfs()
    t_ext4_inline()
    t_write_ext4_dirs()
    t_write_ext4_htree()
    t_ext4_journal_replay()
    t_extract_traversal()
    t_write_ext4_fragmented()
    t_ntfs_compressed_read()
    t_ntfs_lznt1()
    t_ntfs_ads()
    t_errors()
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
