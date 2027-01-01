#!/usr/bin/env python3
"""Build minimal, spec-conformant disk images for every supported format.

Each image encodes a known pattern so the reader can be verified end to end.
Run:  python3 tests/make_images.py  (writes into tests/images/)
"""
import base64
import os
import shutil
import subprocess
import tempfile
import struct
import subprocess
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.join(HERE, "images")
os.makedirs(OUT, exist_ok=True)

CLUSTER = 65536


def pattern(n, tag=b"QEMUFS"):
    block = (tag + b"-" + bytes(range(32))) * (n // 38 + 1)
    return block[:n]


def p(*a):
    return os.path.join(OUT, *a)


def w(name, data):
    with open(p(name), "wb") as f:
        f.write(data)
    print(f"  {name:22s} {len(data):9d} bytes")
    return p(name)


# ---------------------------------------------------------------- qcow2
def make_qcow2(name, version):
    size = 3 * CLUSTER
    l1_off = CLUSTER
    rfc_off = 2 * CLUSTER
    l2_off = 3 * CLUSTER
    data0 = 4 * CLUSTER
    data1 = 5 * CLUSTER
    comp_off = 6 * CLUSTER

    head = bytearray(8 * CLUSTER)
    struct.pack_into(
        ">IIQIIQIIQQIIQ",
        head, 0,
        0x514649FB, version, 0, 0, 16, size, 0, 1, l1_off,
        rfc_off, 1, 0, 0,
    )
    if version == 3:
        struct.pack_into(">QQQII", head, 72, 0, 0, 0, 4, 104)
        head[104] = 0
    # l1
    struct.pack_into(">Q", head, l1_off, l2_off | (1 << 63))
    # refcount table + block (minimal)
    struct.pack_into(">Q", head, rfc_off, 7 * CLUSTER)
    struct.pack_into(">Q", head, 7 * CLUSTER, 8 * CLUSTER)
    # l2
    struct.pack_into(">Q", head, l2_off + 0, data0 | (1 << 63))
    # compressed cluster for logical cluster 1
    cdata = zlib.compress(pattern(CLUSTER, b"COMPRESSED"))
    nb_csectors = (len(cdata) + 511) // 512
    entry = (1 << 62) | comp_off | ((nb_csectors - 1) << (62 - 8))
    struct.pack_into(">Q", head, l2_off + 8, entry)
    # cluster 2 left unallocated -> reads as zero
    head[data0:data0 + CLUSTER] = pattern(CLUSTER, b"QCOW2DATA")
    head[comp_off:comp_off + len(cdata)] = cdata
    # refcount block: 1 for each used cluster (roughly)
    w(name, bytes(head))


# ---------------------------------------------------------------- qcow v1
def make_qcow():
    size = 3 * 4096
    l1_off = 512
    l2_off = 8192
    data0 = 16384
    img = bytearray(addr := 24576)
    struct.pack_into(">IIQIIQBBHIQ", img, 0,
                     0x514649FB, 1, 0, 0, 0, size, 12, 9, 0, 0, l1_off)
    struct.pack_into(">Q", img, l1_off, l2_off | (1 << 63))
    struct.pack_into(">Q", img, l2_off, data0 | (1 << 63))
    # compressed cluster 1
    cdata = zlib.compress(pattern(4096, b"QCOW1CMP"))
    coff = 20480
    entry = (1 << 62) | coff | (len(cdata) << (63 - 12))
    struct.pack_into(">Q", img, l2_off + 8, entry)
    img[data0:data0 + 4096] = pattern(4096, b"QCOW1DAT")
    img[coff:coff + len(cdata)] = cdata
    w("disk.qcow", bytes(img))


# ---------------------------------------------------------------- VDI
def make_vdi():
    size = 2 * 1024 * 1024
    hdr = bytearray(0x400 + 1024 * 1024)
    hdr[0:4] = b"\x7f\x10\xda\xbe"  # text placeholder
    struct.pack_into("<IIII", hdr, 64, 0xBEDA107F, 0x00010001, 0x180, 1)
    struct.pack_into("<I", hdr, 80, 0)
    desc = b"qemu-fs test image"
    hdr[84:84 + len(desc)] = desc
    struct.pack_into("<III", hdr, 340, 0x200, 0x400, 0)
    struct.pack_into("<IIII", hdr, 352, 0, 512, 0, 0)
    struct.pack_into("<Q", hdr, 368, size)
    struct.pack_into("<IIII", hdr, 376, 1024 * 1024, 0, 2, 1)
    hdr[392:408] = bytes(range(16))
    # bmap
    struct.pack_into("<II", hdr, 0x200, 0, 0xFFFFFFFF)
    # data block 0
    hdr[0x400:0x400 + 1024 * 1024] = pattern(1024 * 1024, b"VDIDATA")
    w("disk.vdi", bytes(hdr))


# ---------------------------------------------------------------- VPC
def vpc_footer(size, disk_type, data_offset, checksum=0):
    f = bytearray(512)
    f[0:8] = b"conectix"
    struct.pack_into(">IIQ", f, 8, 2, 0x00010000, data_offset)
    struct.pack_into(">I", f, 24, 0)
    f[28:32] = b"qemu"
    struct.pack_into(">HH", f, 32, 1, 0)
    f[36:40] = b"Wi2k"
    struct.pack_into(">QQ", f, 40, size, size)
    struct.pack_into(">HBB", f, 56, 0, 0, 0)
    struct.pack_into(">II", f, 60, disk_type, checksum)
    f[68:84] = bytes(range(0x10, 0x20))
    return f


def make_vpc_dynamic():
    size = 2 * 1024 * 1024
    block = 2 * 1024 * 1024
    img = bytearray(0x1000 + block + 512)
    img[0:512] = vpc_footer(size, 3, 512)
    dyn = bytearray(1024)
    dyn[0:8] = b"cxsparse"
    struct.pack_into(">QQIII", dyn, 8, 512, 1536, 0x00010000, 1, block)
    img[512:1536] = dyn
    struct.pack_into(">I", img, 1536, 8)  # BAT[0] = sector 8 (0x1000)
    img[0x1200:0x1200 + block] = pattern(block, b"VPCBLK")
    img[-512:] = vpc_footer(size, 3, 512)
    w("disk.vpc", bytes(img))


def make_vpc_fixed():
    size = 512 * 1024
    img = bytearray(size + 512)
    img[0:size] = pattern(size, b"VPCFIX")
    img[-512:] = vpc_footer(size, 2, 0xFFFFFFFFFFFFFFFF)
    w("disk_fixed.vpc", bytes(img))


# ---------------------------------------------------------------- QED
def make_qed():
    cs = 4096
    img = bytearray(4 * cs)
    struct.pack_into("<IIII", img, 0, 0x00444551, cs, 4, 1)
    struct.pack_into("<QQQ", img, 16, 0, 0, 0)
    struct.pack_into("<QQ", img, 40, cs, cs)  # l1 at 4096, image_size 4096
    struct.pack_into("<Q", img, cs, 2 * cs)  # L1[0] -> L2 table
    struct.pack_into("<Q", img, 2 * cs, 3 * cs)  # L2[0] -> data
    img[3 * cs:4 * cs] = pattern(cs, b"QEDDATA")
    w("disk.qed", bytes(img))


# ---------------------------------------------------------------- Bochs
def make_bochs():
    extent = 65536
    disk = extent
    extent_blocks = extent // 512
    bitmap_blocks = ((extent_blocks + 7) // 8 + 511) // 512
    hdr = bytearray(512)
    hdr[0:32] = b"Bochs Virtual HD Image".ljust(32, b"\0")
    hdr[32:48] = b"Redolog".ljust(16, b"\0")
    hdr[48:64] = b"Growing".ljust(16, b"\0")
    struct.pack_into("<IIIII", hdr, 64, 0x00020000, 512, 1, 0, extent)
    struct.pack_into("<I", hdr, 84, 0)
    struct.pack_into("<Q", hdr, 88, disk)
    img = bytearray(516 + 512 + extent)
    img[0:512] = hdr
    struct.pack_into("<I", img, 512, 0)  # catalog[0] = 0
    bm = 516
    img[bm:bm + extent_blocks // 8] = b"\xff" * (extent_blocks // 8)
    data = 516 + bitmap_blocks * 512
    img[data:data + extent] = pattern(extent, b"BOCHSDT")
    w("disk.bochs", bytes(img))


# ---------------------------------------------------------------- cloop
def make_cloop():
    bs = 65536
    n = 3
    blocks = [pattern(bs, b"CLOOP00"), pattern(bs, b"CLOOP01").replace(b"\x00", b"\x01"),
              b"\0" * bs]
    comp = [zlib.compress(b) for b in blocks]
    head = bytearray(136)
    head[0:128] = (b"#!/bin/sh\n#V2.0 Format\n"
                   b"modprobe cloop file=$0 && mount -r -t iso9660 /dev/cloop $1\n").ljust(128, b"\0")
    struct.pack_into(">II", head, 128, bs, n)
    offs = []
    cur = 136 + (n + 1) * 8
    for c in comp:
        offs.append(cur)
        cur += len(c)
    offs.append(cur)
    blob = bytearray(136 + (n + 1) * 8)
    blob[0:136] = head
    for i, o in enumerate(offs):
        struct.pack_into(">Q", blob, 136 + i * 8, o)
    for c in comp:
        blob += c
    w("disk.cloop", bytes(blob))


# ---------------------------------------------------------------- VMDK
def make_vmdk():
    gran = 4  # sectors
    gtes = 4
    capacity = 128  # sectors
    grain_bytes = gran * 512
    hdr = bytearray(512)
    struct.pack_into("<IIIQQQ", hdr, 0, 0x564D444B, 1, 0, capacity, gran, 0)
    struct.pack_into("<Q", hdr, 36, 0)                 # descriptor size
    struct.pack_into("<I", hdr, 44, gtes)              # numGTEsPerGT
    struct.pack_into("<Q", hdr, 48, 0)                 # rgdOffset
    struct.pack_into("<Q", hdr, 56, 0xFFFFFFFFFFFFFFFF)  # gdOffset: at end
    struct.pack_into("<Q", hdr, 64, 0x2000)            # overHead
    hdr[72] = 0
    hdr[73], hdr[74] = 10, 32
    hdr[75], hdr[76] = 13, 10
    struct.pack_into("<H", hdr, 77, 0)
    img = bytearray(0x2000 + grain_bytes * gtes + 32)
    img[0:512] = hdr
    # GT at sector 1
    for i in range(gtes):
        struct.pack_into("<I", img, 512 + i * 4, 2 + i)
    for i in range(gtes):
        img[(2 + i) * 512:(2 + i) * 512 + grain_bytes] = pattern(grain_bytes, f"VMDK{i:02d}".encode())
    # GD at end: 8 entries, entry 0 -> sector 1
    gd_off = len(img) - 32
    struct.pack_into("<I", img, gd_off, 1)
    w("disk.vmdk", bytes(img))


# ---------------------------------------------------------------- parallels
def make_parallels():
    tracks = 2048
    size = tracks * 512
    img = bytearray(1024 + size)
    hdr = bytearray(64)
    hdr[0:16] = b"WithoutFreeSpace"
    struct.pack_into("<IIIIIQIIQ", hdr, 16, 2, 16, 1, tracks, 1, size // 512, 0x746F6E59, 2, 0)
    img[0:64] = hdr
    struct.pack_into("<I", img, 64, 2)  # BAT[0] = sector 2 -> 1024
    img[1024:1024 + size] = pattern(size, b"PRLDATA")
    w("disk.parallels", bytes(img))


# ---------------------------------------------------------------- DMG
def make_dmg():
    payload = pattern(4096, b"DMGDATA")
    # one RAW chunk
    descs = bytearray()
    def desc(kind, sector, count, off, ln, comment=0):
        return struct.pack(">IIQQQQ", kind, comment, sector, count, off, ln)
    descs += desc(0x00000001, 0, 8, 0, len(payload))
    descs += desc(0xffffffff, 0, 0, 0, 0)
    mish = bytearray(0xCC)
    mish[0:4] = b"mish"
    struct.pack_into(">I", mish, 4, 1)
    struct.pack_into(">QQQ", mish, 8, 0, 8, 0)
    struct.pack_into(">II", mish, 32, 1, 2)
    mish += descs
    b64 = base64.b64encode(bytes(mish)).decode()
    xml = ("<?xml version=\"1.0\"?><plist version=\"1.0\"><dict>"
           "<key>resource-fork</key><dict><key>blkx</key><array><dict>"
           "<key>Attributes</key><string>0x0050</string>"
           "<key>Data</key><data>" + b64 + "</data>"
           "<key>Name</key><string>whole disk</string>"
           "</dict></array></dict></dict></plist>").encode()
    koly = bytearray(512)
    koly[0:4] = b"koly"
    struct.pack_into(">I", koly, 4, 4)
    struct.pack_into(">I", koly, 8, 512)
    struct.pack_into(">QQ", koly, 24, 0, len(payload))
    struct.pack_into(">QQ", koly, 0xD8, len(payload), len(xml))
    struct.pack_into(">Q", koly, 492, 8)  # SectorCount
    w("disk.dmg", payload + xml + bytes(koly))


# ---------------------------------------------------------------- VHDX
def make_vhdx():
    block = 1 << 20
    size = 2 * block
    img = bytearray(4 * block)
    img[0:8] = b"vhdxfile"
    # region table at 0x10000
    rt = 0x10000
    img[rt:rt + 4] = b"regi"
    struct.pack_into("<II", img, rt + 8, 2, 0)
    bat_guid = bytes([0x66, 0x77, 0xc2, 0x2d, 0x23, 0xf6, 0x00, 0x42, 0x9d, 0x64, 0x11, 0x5e, 0x9b, 0xfd, 0x4a, 0x08])
    meta_guid = bytes([0x06, 0xa2, 0x7c, 0x8b, 0x90, 0x47, 0x9a, 0x4b, 0xb8, 0xfe, 0x57, 0x5f, 0x05, 0x0f, 0x88, 0x6e])
    for i, (g, off) in enumerate([(bat_guid, block), (meta_guid, 2 * block)]):
        b = rt + 16 + i * 32
        img[b:b + 16] = g
        struct.pack_into("<QII", img, b + 16, off, block, 1)
    # metadata region
    m = 2 * block
    img[m:m + 8] = b"metadata"
    struct.pack_into("<H", img, m + 10, 3)
    params_guid = bytes([0x37, 0x67, 0xa1, 0xca, 0x36, 0xfa, 0x43, 0x4d, 0xb3, 0xb6, 0x33, 0xf0, 0xaa, 0x44, 0xe7, 0x6b])
    vsize_guid = bytes([0x24, 0x42, 0xa5, 0x2f, 0x1b, 0xcd, 0x76, 0x48, 0xb2, 0x11, 0x5d, 0xbe, 0xd8, 0x3b, 0xf4, 0xb8])
    ls_guid = bytes([0x1d, 0xbf, 0x41, 0x81, 0x6f, 0xa9, 0x09, 0x47, 0xba, 0x47, 0xf2, 0x33, 0xa8, 0xfa, 0xab, 0x5f])
    items = [(params_guid, struct.pack("<II", block, 0), 8),
             (vsize_guid, struct.pack("<Q", size), 8),
             (ls_guid, struct.pack("<I", 512), 4)]
    data_off = 0x1000
    for i, (g, payload, ln) in enumerate(items):
        e = m + 32 + i * 32
        img[e:e + 16] = g
        struct.pack_into("<III", img, e + 16, data_off + i * 0x100, ln, 0)
        img[m + data_off + i * 0x100:m + data_off + i * 0x100 + len(payload)] = payload
    # BAT
    struct.pack_into("<Q", img, block, 3 | (6 << 20))
    struct.pack_into("<Q", img, block + 8, 0)
    img[3 * block:4 * block] = pattern(block, b"VHDXDAT")
    w("disk.vhdx", bytes(img))



# ---------------------------------------------------------------- qcow2 ext L2
def make_qcow2_extl2():
    size = 2 * CLUSTER
    l1_off, l2_off, data0 = CLUSTER, 2 * CLUSTER, 3 * CLUSTER
    head = bytearray(4 * CLUSTER)
    struct.pack_into(">IIQIIQIIQQIIQ", head, 0,
                     0x514649FB, 3, 0, 0, 16, size, 0, 1, l1_off, 0, 0, 0, 0)
    struct.pack_into(">QQQII", head, 72, 1 << 4, 0, 0, 4, 104)
    struct.pack_into(">Q", head, l1_off, l2_off | (1 << 63))
    # first u64: host offset; second u64: bitmap (16 of 32 subclusters allocated)
    struct.pack_into(">QQ", head, l2_off, data0, 0x0000FFFF)
    head[data0:data0 + CLUSTER] = pattern(CLUSTER, b"EXT_L2DA")
    w("disk_extl2.qcow2", bytes(head))


# ---------------------------------------------------------------- vmdk stream
def make_vmdk_stream():
    gran, gtes, capacity = 4, 4, 128
    grain_bytes = gran * 512
    hdr = bytearray(512)
    struct.pack_into("<IIIQQQ", hdr, 0, 0x564D444B, 3, 1 << 16, capacity, gran, 0)
    struct.pack_into("<Q", hdr, 36, 0)
    struct.pack_into("<I", hdr, 44, gtes)
    struct.pack_into("<Q", hdr, 48, 0)
    struct.pack_into("<Q", hdr, 56, 0xFFFFFFFFFFFFFFFF)
    struct.pack_into("<Q", hdr, 64, 0x2000)
    struct.pack_into("<H", hdr, 77, 1)
    img = bytearray(0x2000 + (grain_bytes + 64) * gtes + 32)
    img[0:512] = hdr
    for i in range(gtes):
        struct.pack_into("<I", img, 512 + i * 4, 2 + i * 4)
    for i in range(gtes):
        pos = (2 + i * 4) * 512
        payload = zlib.compress(pattern(grain_bytes, f"VMDKS{i:02d}".encode()))
        img[pos:pos + 8] = struct.pack("<Q", i * gran)
        img[pos + 8:pos + 12] = struct.pack("<I", len(payload))
        img[pos + 12:pos + 12 + len(payload)] = payload
    gd_off = len(img) - 32
    struct.pack_into("<I", img, gd_off, 1)
    w("disk_stream.vmdk", bytes(img))


# ---------------------------------------------------------------- DMG zlib
def make_dmg_zlib():
    raw = pattern(4096, b"DMGZLIB")
    comp = zlib.compress(raw)
    # UDIF chunk kinds: 0x80000005 = ZLIB, 0x00000002 = ignored (zeros),
    # 0xffffffff = terminator.  mish header is 0xcc bytes, then 40-byte
    # descriptors; sectors in descriptors are relative to mish start sector.
    descs = struct.pack(">IIQQQQ", 0x80000005, 0, 0, 8, 0, len(comp))
    descs += struct.pack(">IIQQQQ", 0x00000002, 0, 8, 8, 0, 0)
    descs += struct.pack(">IIQQQQ", 0xffffffff, 0, 16, 0, 0, 0)
    mish = bytearray(0xCC)
    mish[0:4] = b"mish"
    struct.pack_into(">I", mish, 4, 1)
    struct.pack_into(">QQQ", mish, 8, 0, 16, 0)
    struct.pack_into(">II", mish, 32, 1, 3)
    mish += descs
    b64 = base64.b64encode(bytes(mish)).decode()
    xml = ("<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>blkx</key><array>"
           "<dict><key>Data</key><data>" + b64 + "</data></dict></array></dict></plist>").encode()
    koly = bytearray(512)
    koly[0:4] = b"koly"
    struct.pack_into(">I", koly, 4, 4)
    struct.pack_into(">I", koly, 8, 512)
    struct.pack_into(">QQ", koly, 24, 0, len(comp))
    struct.pack_into(">QQ", koly, 0xD8, len(comp), len(xml))
    struct.pack_into(">Q", koly, 492, 16)  # SectorCount
    w("disk_zlib.dmg", comp + xml + bytes(koly))


# ---------------------------------------------------------------- qcow2 backing
def make_qcow2_backing_pair():
    size = 2 * CLUSTER
    # base image: cluster 0 holds BASEDATA
    base = bytearray(4 * CLUSTER)
    struct.pack_into(">IIQIIQIIQQIIQ", base, 0,
                     0x514649FB, 3, 0, 0, 16, size, 0, 1, CLUSTER, 0, 0, 0, 0)
    struct.pack_into(">QQQII", base, 72, 0, 0, 0, 4, 104)
    struct.pack_into(">Q", base, CLUSTER, 2 * CLUSTER | (1 << 63))
    struct.pack_into(">Q", base, 2 * CLUSTER, 3 * CLUSTER | (1 << 63))
    base[3 * CLUSTER:4 * CLUSTER] = pattern(CLUSTER, b"BASEDATA")
    w("base.qcow2", bytes(base))

    # overlay: cluster 0 unallocated (falls through to base), cluster 1 local
    name = b"base.qcow2"
    name_off = 200
    ov = bytearray(5 * CLUSTER)
    struct.pack_into(">IIQIIQIIQQIIQ", ov, 0,
                     0x514649FB, 3, name_off, len(name), 16, size, 0, 1,
                     CLUSTER, 0, 0, 0, 0)
    struct.pack_into(">QQQII", ov, 72, 0, 0, 0, 4, 104)
    ov[name_off:name_off + len(name)] = name
    struct.pack_into(">Q", ov, CLUSTER, 2 * CLUSTER | (1 << 63))
    struct.pack_into(">Q", ov, 2 * CLUSTER, 0)  # slot 0 -> backing
    struct.pack_into(">Q", ov, 2 * CLUSTER + 8, 3 * CLUSTER | (1 << 63))
    ov[3 * CLUSTER:4 * CLUSTER] = pattern(CLUSTER, b"OVERLAYD")
    w("overlay.qcow2", bytes(ov))


# ---------------------------------------------------------------- FAT32
def make_fat32():
    """Prefer a real mformat/mcopy volume (spec-conformant); fall back to the
    hand-built minimal image when mtools is absent."""
    def find(name):
        exe = shutil.which(name)
        if exe:
            return exe
        for d in (os.environ.get("MTOOLS_DIR", ""), "/tmp/mtools-4.0.44"):
            cand = os.path.join(d, name) if d else ""
            if cand and os.path.exists(cand):
                return cand
        return None

    mformat = find("mformat")
    mcopy = find("mcopy")
    if mformat and mcopy:
        img = os.path.join(OUT, "fat32.img")
        with open(img, "wb") as f:
            f.write(b"\0" * (64 << 20))
        env = dict(os.environ)
        env["MTOOLS_SKIP_CHECK"] = "1"
        subprocess.run([mformat, "-C", "-F", "-T", "131072", "-i", img, "::"], check=True, env=env)
        src = os.path.join(OUT, "fat_hello.txt")
        with open(src, "wb") as f:
            f.write(b"Hello from FAT32 inside qemu-fs\n")
        subprocess.run([mcopy, "-i", img, src, "::/hello.txt"], check=True, env=env)
        print("fat32 (mtools) ->", img)
        return img
    bps, spc = 512, 1
    reserved, nfats, fat_size = 32, 2, 32
    total = 8192
    root_cluster = 2
    data_start = (reserved + nfats * fat_size) * bps
    bs = bytearray(512)
    bs[0:3] = b"\xeb\x58\x90"
    bs[3:11] = b"QEMUFS  "
    struct.pack_into("<HBHBHHBHHHII", bs, 11, bps, spc, reserved, nfats, 0, 0, 0xF8, 0, 63, 255, 0, total)
    struct.pack_into("<IHHI", bs, 36, fat_size, 0, 0, root_cluster)
    struct.pack_into("<H", bs, 48, 1)
    bs[71:82] = b"QEMUFS32   "
    bs[82:90] = b"FAT32   "
    bs[510:512] = b"\x55\xaa"

    img = bytearray(total * bps)
    img[0:512] = bs
    fat = bytearray(fat_size * bps)
    for i, v in enumerate([0x0FFFFFF8, 0x0FFFFFFF, 0x0FFFFFFF, 0x0FFFFFFF]):
        struct.pack_into("<I", fat, i * 4, v)
    for i in range(nfats):
        base = (reserved + i * fat_size) * bps
        img[base:base + len(fat)] = fat
    # root dir at cluster 2
    root = data_start + (root_cluster - 2) * bps
    def dirent(name11, attr, cluster, size):
        e = bytearray(32)
        e[0:11] = name11
        e[11] = attr
        struct.pack_into("<H", e, 20, (cluster >> 16) & 0xFFFF)
        struct.pack_into("<H", e, 26, cluster & 0xFFFF)
        struct.pack_into("<I", e, 28, size)
        return bytes(e)
    content = b"Hello from FAT32 inside qemu-fs\n"
    # LFN for hello.txt
    lfn_chars = "hello.txt"
    units = lfn_chars.encode("utf-16le")
    lfn = bytearray(32)
    lfn[0] = 0x41  # seq 1, last
    lfn[11] = 0x0F
    lfn[13] = 0x00
    lfn[26:28] = b"\0\0"
    payload = units.ljust(26, b"\xff")[:26]
    lfn[1:11] = payload[0:10]
    lfn[14:26] = payload[10:22]
    lfn[28:32] = payload[22:26]
    entries = bytes(lfn) + dirent(b"HELLO   TXT", 0x20, 3, len(content))
    img[root:root + len(entries)] = entries
    # cluster 3 data
    c3 = data_start + (3 - 2) * bps
    img[c3:c3 + len(content)] = content
    w("fat32.img", bytes(img))


# ---------------------------------------------------------------- ext4 + partitions
def make_ext4(dirpath, name, size_mb=16):
    """Build an ext4 image and populate it with debugfs (no root needed)."""
    path = p(name)
    blocks = size_mb * 1024 * 1024 // 1024
    with open(path, "wb") as f:
        f.truncate(size_mb * 1024 * 1024)
    subprocess.run(["mkfs.ext4", "-F", "-q", "-b", "1024", path, str(blocks)], check=True)
    script = []
    for root, dirs, files in os.walk(dirpath):
        rel = os.path.relpath(root, dirpath)
        parts = [] if rel == "." else rel.split(os.sep)
        for d in parts:
            script.append("mkdir /" + "/".join(parts[: parts.index(d) + 1]))
        for fn in files:
            src = os.path.join(root, fn)
            dst = "/".join(parts + [fn])
            script.append(f"write {src} {dst}")
    with open("/tmp/ext4_debugfs.cmd", "w") as f:
        f.write("\n".join(script) + "\n")
    subprocess.run(["debugfs", "-w", "-f", "/tmp/ext4_debugfs.cmd", path],
                   check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    print(f"  {name:22s} {os.path.getsize(path):9d} bytes (mkfs.ext4 + debugfs)")
    return path


def make_mbr(ext_img):
    ext = open(ext_img, "rb").read()
    start = 2048
    total = 4096
    img = bytearray((start + total) * 512)
    # boot code marker
    img[0:4] = b"\xfa\xf4\x00\x00"
    e = 446
    img[e] = 0x80
    img[e + 4] = 0x83
    struct.pack_into("<II", img, e + 8, start, total)
    img[510:512] = b"\x55\xaa"
    img[start * 512:start * 512 + len(ext)] = ext
    w("mbr_ext4.img", bytes(img))


def make_dual(fat_img, ext_img):
    """MBR with partition 1 = FAT32 and partition 2 = ext4 (both with /hello.txt)."""
    fat = open(fat_img, "rb").read()
    ext = open(ext_img, "rb").read()
    start1 = 2048
    count1 = (len(fat) + 511) // 512
    start2 = ((start1 + count1 + 2047) // 2048) * 2048
    count2 = (len(ext) + 511) // 512
    img = bytearray((start2 + count2) * 512)
    img[510:512] = b"\x55\xaa"
    for slot, ptype, start, count in ((0, 0x0C, start1, count1), (1, 0x83, start2, count2)):
        e = 446 + slot * 16
        img[e + 4] = ptype
        struct.pack_into("<II", img, e + 8, start, count)
    img[start1 * 512:start1 * 512 + len(fat)] = fat
    img[start2 * 512:start2 * 512 + len(ext)] = ext
    w("dual.img", bytes(img))


def make_gpt(ext_img):
    ext = open(ext_img, "rb").read()
    start = 2048
    total = 4096
    nsec = start + total + 33
    img = bytearray(nsec * 512)
    # protective MBR
    img[446 + 4] = 0xEE
    struct.pack_into("<II", img, 446 + 8, 1, min(nsec - 1, 0xFFFFFFFF))
    img[510:512] = b"\x55\xaa"
    entries = bytearray(128 * 128)
    entries[0:16] = bytes.fromhex("af3dc60f8384729d8e793d69d8477de4")  # linux fs (mixed endian below fixed)
    # proper little-endian GUID for 0fc63daf-8483-4772-8e79-3d69d8477de4
    entries[0:16] = bytes([0xaf, 0x3d, 0xc6, 0x0f, 0x83, 0x84, 0x72, 0x47, 0x8e, 0x79, 0x3d, 0x69, 0xd8, 0x47, 0x7d, 0xe4])
    entries[16:32] = bytes(range(16, 32))
    struct.pack_into("<QQQ", entries, 32, start, start + total - 1, 0)
    nm = "rootfs".encode("utf-16le")
    entries[56:56 + len(nm)] = nm
    img[1024:1024 + len(entries)] = entries
    # header
    hdr = bytearray(92)
    hdr[0:8] = b"EFI PART"
    struct.pack_into("<IIIIQQQQ", hdr, 8, 0x00010000, 92, 0, 0, 1, nsec - 1, 34, nsec - 34)
    hdr[56:72] = bytes(range(16))
    struct.pack_into("<QII", hdr, 72, 2, 128, 128)
    struct.pack_into("<I", hdr, 88, zlib.crc32(entries) & 0xFFFFFFFF)
    struct.pack_into("<I", hdr, 16, zlib.crc32(bytes(hdr)) & 0xFFFFFFFF)
    img[512:512 + 92] = hdr
    # backup entries + header
    bstart = (nsec - 33) * 512
    img[bstart:bstart + len(entries)] = entries
    bh = bytearray(hdr)
    struct.pack_into("<Q", bh, 24, nsec - 1)
    struct.pack_into("<Q", bh, 32, 2)
    struct.pack_into("<Q", bh, 72, nsec - 33)
    struct.pack_into("<I", bh, 16, 0)
    struct.pack_into("<I", bh, 16, zlib.crc32(bytes(bh)) & 0xFFFFFFFF)
    img[bstart - 512:bstart - 512 + 92] = bh
    img[start * 512:start * 512 + len(ext)] = ext
    w("gpt_ext4.img", bytes(img))


def make_ext4_sparse():
    """4 MiB ext4 with a legal sparse file whose i_size is far beyond the
    volume, plus a 60-byte fast symlink (the ext4 fast-symlink limit)."""
    mkfs = shutil.which("mkfs.ext4")
    dbg = shutil.which("debugfs")
    if not mkfs or not dbg:
        print("skip ext4 sparse: mkfs.ext4/debugfs not found")
        return None
    img = p("ext4_sparse.img")
    if os.path.exists(img):
        os.remove(img)
    subprocess.run([mkfs, "-F", "-q", "-b", "4096", img, "1024"], check=True,
                   stdout=subprocess.DEVNULL)
    head = os.path.join(OUT, "_sparse_head.bin")
    with open(head, "wb") as f:
        f.write(b"HEAD" + b"\0" * 4092)
    script = os.path.join(OUT, "_sparse.dbg")
    with open(script, "w") as f:
        f.write("write %s /sparse.bin\n" % head)
        f.write("sif /sparse.bin size 1000000000\n")
        f.write("sif /sparse.bin blocks 8\n")
        f.write("symlink /longlink %s\n" % ("a" * 60))
    subprocess.run([dbg, "-w", "-f", script, img], check=True,
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    os.remove(head)
    os.remove(script)
    print(f"  ext4_sparse.img{'':10s} {os.path.getsize(img):9d} bytes (mkfs.ext4 + debugfs)")
    return img


def make_squashfs():
    """SquashFS fixtures: gzip/xz/lz4/zstd, no-fragments and always-fragments.

    Generated with mksquashfs when available; the committed images are used by
    t_squashfs so the test suite does not need squashfs-tools installed.
    """
    mk = shutil.which("mksquashfs")
    if not mk:
        print("skip squashfs: mksquashfs not found")
        return
    root = tempfile.mkdtemp(prefix="qemu-fs-sqroot-")
    os.makedirs(os.path.join(root, "sub"))
    os.makedirs(os.path.join(root, "many"))
    with open(os.path.join(root, "hello.txt"), "w") as f:
        f.write("Hello from squashfs\n" * 8)
    with open(os.path.join(root, "big.txt"), "wb") as f:
        f.write(pattern(400000, b"SQFSBIG"))
    open(os.path.join(root, "empty.txt"), "wb").close()
    with open(os.path.join(root, "sub", "nested.bin"), "wb") as f:
        f.write(pattern(100000, b"NESTED"))
    with open(os.path.join(root, "sparse.bin"), "wb") as f:
        f.write(b"A" * 1000)
        f.seek(200000)
        f.write(b"B" * 1000)
    with open(os.path.join(root, "long_" + "n" * 180 + ".txt"), "wb") as f:
        f.write(b"long name")
    os.link(os.path.join(root, "hello.txt"), os.path.join(root, "hard.txt"))
    os.symlink("hello.txt", os.path.join(root, "link"))
    for i in range(300):
        with open(os.path.join(root, "many", "f%03d.txt" % i), "w") as f:
            f.write("file %d\n" % i)
    for comp in ("gzip", "xz", "lz4", "zstd"):
        out = p("sq_%s.img" % comp)
        subprocess.run([mk, root, out, "-comp", comp, "-b", "65536", "-noappend", "-quiet"],
                       check=True, stdout=subprocess.DEVNULL)
        print(f"  sq_{comp}.img{'':13s} {os.path.getsize(out):9d} bytes (mksquashfs)")
    out = p("sq_nofrag.img")
    subprocess.run([mk, root, out, "-comp", "xz", "-b", "4096", "-no-fragments",
                    "-noappend", "-quiet"], check=True, stdout=subprocess.DEVNULL)
    print(f"  sq_nofrag.img{'':12s} {os.path.getsize(out):9d} bytes (mksquashfs)")
    # separate image with a 6000-entry directory (~1.2 MiB of names)
    big = tempfile.mkdtemp(prefix="qemu-fs-sqbig-")
    os.makedirs(os.path.join(big, "huge"))
    for i in range(6000):
        name = "file_%04d_" % i + "x" * 170
        open(os.path.join(big, "huge", name), "wb").close()
    out = p("sq_bigdir.img")
    subprocess.run([mk, big, out, "-comp", "xz", "-b", "65536", "-noappend", "-quiet"],
                   check=True, stdout=subprocess.DEVNULL)
    print(f"  sq_bigdir.img{'':11s} {os.path.getsize(out):9d} bytes (mksquashfs)")
    shutil.rmtree(root, ignore_errors=True)
    shutil.rmtree(big, ignore_errors=True)


def _sq_tool():
    mk = shutil.which("mksquashfs")
    if mk:
        return mk
    d = os.environ.get("SQUASHFS_TOOLS")
    if d:
        for sub in ("", "squashfs-tools", "sbin", "bin"):
            cand = os.path.join(d, sub, "mksquashfs")
            if os.path.exists(cand):
                return cand
    return None


def make_squashfs_xattr():
    """SquashFS image carrying user.* xattrs on files and a directory,
    including binary, empty, shared and long (out-of-line) values."""
    mk = _sq_tool()
    if not mk:
        print("skip squashfs xattr: mksquashfs not found")
        return
    root = tempfile.mkdtemp(prefix="qemu-fs-sqxattr-")
    try:
        os.makedirs(os.path.join(root, "dir"))
        with open(os.path.join(root, "x.txt"), "w") as f:
            f.write("xattr fixture\n")
        with open(os.path.join(root, "same.txt"), "w") as f:
            f.write("shared value\n")
        os.symlink("x.txt", os.path.join(root, "link"))
        os.setxattr(os.path.join(root, "x.txt"), "user.color", b"blue")
        os.setxattr(os.path.join(root, "x.txt"), "user.bin", b"\x00\x01\xff\x80")
        os.setxattr(os.path.join(root, "x.txt"), "user.empty", b"")
        os.setxattr(os.path.join(root, "same.txt"), "user.color", b"blue")
        os.setxattr(os.path.join(root, "same.txt"), "user.long", b"L" * 4000)
        os.setxattr(os.path.join(root, "dir"), "user.dir", b"yes")
        out = p("sq_xattr.img")
        subprocess.run([mk, root, out, "-comp", "gzip", "-noappend", "-quiet",
                        "-xattrs"], check=True, stdout=subprocess.DEVNULL)
        print(f"  sq_xattr.img{'':12s} {os.path.getsize(out):9d} bytes (mksquashfs)")
    finally:
        shutil.rmtree(root, ignore_errors=True)


def make_exfat_image():
    try:
        from make_exfat import build as build_exfat
        from make_exfat import tool as exfat_tool
    except Exception as e:
        print(f"skip exfat: {e}")
        return
    if not exfat_tool("mkfs.exfat"):
        print("skip exfat: mkfs.exfat not found")
        return
    build_exfat(p("exfat.img"))


def main():
    print("building test images:")
    make_qcow2("disk.qcow2", 3)
    make_qcow2("disk_v2.qcow2", 2)
    make_qcow2_extl2()
    make_qcow2_backing_pair()
    make_qcow()
    make_vdi()
    make_vpc_dynamic()
    make_vpc_fixed()
    make_qed()
    make_bochs()
    make_cloop()
    make_vmdk()
    make_vmdk_stream()
    make_parallels()
    make_dmg()
    make_dmg_zlib()
    make_vhdx()
    make_fat32()
    root = os.path.join(OUT, "ext4root")
    os.makedirs(os.path.join(root, "etc"), exist_ok=True)
    with open(os.path.join(root, "hello.txt"), "w") as f:
        f.write("Hello from ext4 inside qemu-fs\n" * 20)
    with open(os.path.join(root, "etc", "hostname"), "w") as f:
        f.write("qemu-fs-test\n")
    big = pattern(70000, b"EXT4BIG")
    with open(os.path.join(root, "big.bin"), "wb") as f:
        f.write(big)
    ext = make_ext4(root, "ext4.img", 16)
    make_mbr(ext)
    make_dual(os.path.join(OUT, "fat32.img"), ext)
    make_gpt(ext)
    make_ntfs()
    make_ext4_inline()
    make_ntfs_extras()
    make_squashfs()
    make_squashfs_xattr()
    make_exfat_image()
    make_ext4_sparse()
    from make_lvm import make_lvm_images
    make_lvm_images(OUT)
    from make_qcow2_variants import main as make_qcow2_variants
    make_qcow2_variants()
    print("done ->", OUT)

def make_ext4_inline():
    """ext4 with inline_data, plus one small file stored inside its inode."""
    mkfs = shutil.which("mkfs.ext4")
    dbg = shutil.which("debugfs")
    if not mkfs or not dbg:
        print("skip ext4 inline_data: mkfs.ext4/debugfs not found")
        return None
    img = os.path.join(OUT, "ext4_inline.img")
    with open(img, "wb") as f:
        f.write(b"\0" * (8 << 20))
    subprocess.run([mkfs, "-q", "-F", "-O", "inline_data,metadata_csum,64bit", "-b", "1024", img], check=True)
    src = os.path.join(OUT, "inline_small.txt")
    with open(src, "w") as f:
        f.write("inline test content\n")
    subprocess.run([dbg, "-w", "-R", f"write {src} /small.txt", img], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    # debugfs bypasses the journal, so mark the volume cleanly unmounted by hand
    blob = bytearray(open(img, "rb").read())
    state = struct.unpack_from("<H", blob, 1024 + 0x3A)[0]
    struct.pack_into("<H", blob, 1024 + 0x3A, (state | 1) & ~2)
    with open(img, "wb") as f:
        f.write(blob)
    print("ext4 inline ->", img)
    return img


def make_ntfs_extras():
    """Build an ADS image and a compressed-stream image from ntfs.img."""
    base = os.path.join(OUT, "ntfs.img")
    if not os.path.exists(base):
        print("skip ntfs extras: no ntfs.img")
        return
    cp = _ntfs_tool("ntfscp")
    if not cp:
        print("skip ntfs extras: ntfscp not found")
        return
    env = dict(os.environ)
    tools = os.environ.get("NTFS_TOOLS")
    if tools:
        env["LD_LIBRARY_PATH"] = os.path.join(os.path.dirname(tools.rstrip("/")), "libntfs-3g", ".libs") + ":" + env.get("LD_LIBRARY_PATH", "")
    # 1) alternate data stream attached to hello.txt
    ads = os.path.join(OUT, "ntfs_ads.img")
    shutil.copyfile(base, ads)
    payload = os.path.join(OUT, "stream_payload.txt")
    with open(payload, "w") as f:
        f.write("stream payload here\n")
    subprocess.run([cp, "-f", "-N", "myStream", ads, payload, "/hello.txt"], check=True, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    print("ntfs ads ->", ads)
    # 2) a stream flagged compressed, holding one stored (0x8000) chunk; the
    #    compressor itself is out of scope, this exercises the read path
    import gc
    import qemu_fs as q
    comp = os.path.join(OUT, "ntfs_compressed.img")
    shutil.copyfile(base, comp)
    img = q.open(comp, writable=True)
    fs = img.filesystem()
    src_data = (b"hello compressed world. " * 150)[:3000]
    fs.create("/comp.bin", src_data)
    del fs, img
    gc.collect()
    blob = bytearray(open(comp, "rb").read())
    mft_lcn = struct.unpack_from("<Q", blob, 0x30)[0]
    bps = struct.unpack_from("<H", blob, 0x0B)[0]
    cs = bps * blob[0x0D]
    mbase = mft_lcn * cs
    for n in range(16, 200):
        rec = memoryview(blob)[mbase + n * 1024: mbase + (n + 1) * 1024]
        if rec[:4] != b"FILE":
            continue
        off = struct.unpack_from("<H", rec, 0x14)[0]
        name = None
        data_off = None
        while off + 8 <= 1024:
            t = struct.unpack_from("<I", rec, off)[0]
            ln = struct.unpack_from("<I", rec, off + 4)[0]
            if t == 0xFFFFFFFF:
                break
            if t == 0x30:
                vo = struct.unpack_from("<H", rec, off + 0x14)[0]
                nl = rec[off + vo + 64]
                name = bytes(rec[off + vo + 66:off + vo + 66 + 2 * nl]).decode("utf-16le")
            if t == 0x80:
                data_off = off
            off += ln
        if name == "comp.bin":
            break
    a = mbase + n * 1024 + data_off
    rl_off = struct.unpack_from("<H", blob, a + 32)[0]
    rl = blob[a + rl_off:a + rl_off + 12]
    ls = rl[0] & 0xF
    osz = rl[0] >> 4
    lcn = int.from_bytes(rl[1 + ls:1 + ls + osz], "little", signed=True)
    struct.pack_into("<H", blob, a + 12, 0x0001)  # compressed flag
    struct.pack_into("<H", blob, a + 34, 4)       # 16-cluster compression unit
    chunk = bytearray(cs)
    struct.pack_into("<H", chunk, 0, 0x8000 | (len(src_data) - 1))
    chunk[2:2 + len(src_data)] = src_data
    blob[lcn * cs:lcn * cs + cs] = chunk
    with open(comp, "wb") as f:
        f.write(blob)
    print("ntfs compressed ->", comp)


def _ntfs_tool(name):
    """Locate mkntfs/ntfscp either on PATH or via NTFS_TOOLS=<dir>."""
    exe = shutil.which(name)
    if exe:
        return exe
    d = os.environ.get("NTFS_TOOLS")
    if d:
        p = os.path.join(d, name)
        if os.path.exists(p):
            return p
    return None


def make_ntfs():
    """Build a real NTFS image with mkntfs + ntfscp when they are available.

    Set NTFS_TOOLS=/path/to/ntfsprogs to use an unlinking local build; the
    NTFS tests are skipped when no tool is found.
    """
    mk = _ntfs_tool("mkntfs")
    cp = _ntfs_tool("ntfscp")
    if not mk or not cp:
        print("skip ntfs: mkntfs/ntfscp not found")
        return None
    env = dict(os.environ)
    tools = os.environ.get("NTFS_TOOLS")
    if tools:
        env["LD_LIBRARY_PATH"] = os.path.join(os.path.dirname(tools.rstrip("/")), "libntfs-3g", ".libs") + ":" + env.get("LD_LIBRARY_PATH", "")
    img = os.path.join(OUT, "ntfs.img")
    with open(img, "wb") as f:
        f.write(b"\0" * (32 << 20))
    subprocess.run([mk, "-F", "-Q", "-L", "RUSTFS", img], check=True, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    src = os.path.join(OUT, "ntfsroot")
    os.makedirs(src, exist_ok=True)
    files = {}
    with open(os.path.join(src, "hello.txt"), "w") as f:
        f.write("Hello from NTFS inside qemu-fs\n")
    files["/hello.txt"] = os.path.join(src, "hello.txt")
    big = pattern(300000, b"NTFSBIG")
    with open(os.path.join(src, "big.bin"), "wb") as f:
        f.write(big)
    files["/big.bin"] = os.path.join(src, "big.bin")
    # enough entries to force the directory index out of $INDEX_ROOT into
    # $INDEX_ALLOCATION (INDX) blocks
    for i in range(80):
        name = "n%03d.txt" % i
        with open(os.path.join(src, name), "w") as f:
            f.write("file number %d content\n" % i)
        files["/" + name] = os.path.join(src, name)
    for dst, local in files.items():
        r = subprocess.run([cp, "-f", img, local, dst], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        if r.returncode != 0:
            print("ntfscp failed for", dst, r.stderr.decode()[:120])
    # wrap the NTFS volume in an MBR partition to exercise the partition layer
    data = open(img, "rb").read()
    start = 2048
    total = (start + len(data) // 512 + 2048) * 512
    raw = bytearray(b"\0" * total)
    raw[0:4] = (0x12345678).to_bytes(4, "little")
    p = 446
    raw[p] = 0x80
    raw[p + 4] = 0x07  # NTFS/exFAT/HPFS
    raw[p + 8:p + 12] = start.to_bytes(4, "little")
    raw[p + 12:p + 16] = (len(data) // 512).to_bytes(4, "little")
    raw[510:512] = b"\x55\xaa"
    raw[start * 512:start * 512 + len(data)] = data
    with open(os.path.join(OUT, "mbr_ntfs.img"), "wb") as f:
        f.write(raw)
    print("ntfs ->", img)
    return img


if __name__ == "__main__":
    main()
