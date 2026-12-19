#!/usr/bin/env python3
"""Create a small exFAT test image with realistic directory entries.

Requires mkfs.exfat from exfatprogs (PATH or EXFAT_TOOLS dir).  The resulting
image puts files in the root directory and a nested subdirectory, exercises
both FAT-chained and NoFatChain (contiguous) streams, a file whose
ValidDataLength is shorter than DataLength, an empty file, a read-only file,
long UTF-16 names and case-insensitive lookup.
"""
import os
import shutil
import struct
import subprocess
import sys
import tempfile

CLUSTER = 4096


def tool(name):
    e = shutil.which(name)
    if e:
        return e
    d = os.environ.get("EXFAT_TOOLS")
    if d:
        for sub in ("", "sbin", "bin"):
            p = os.path.join(d, sub, name)
            if os.path.exists(p):
                return p
    return None


def calc_hash(units, upcase):
    ck = 0
    for u in units:
        ch = upcase[u]
        ck = ((ck << 15) | (ck >> 1)) & 0xFFFF
        ck = (ck + (ch & 0xFF)) & 0xFFFF
        ck = ((ck << 15) | (ck >> 1)) & 0xFFFF
        ck = (ck + (ch >> 8)) & 0xFFFF
    return ck


def calc_set_checksum(dset):
    ck = 0
    for idx, entry in enumerate(dset):
        for i in range(32):
            if idx == 0 and i in (2, 3):
                continue
            ck = ((ck << 15) | (ck >> 1)) & 0xFFFF
            ck = (ck + entry[i]) & 0xFFFF
    return ck


def unix_to_exfat(ts):
    # UTC timestamp -> exFAT local (UTC+0, tz byte 0x80 = valid offset 0).
    import datetime
    dt = datetime.datetime.fromtimestamp(ts, datetime.timezone.utc)
    date = ((dt.year - 1980) << 9) | (dt.month << 5) | dt.day
    time = (dt.hour << 11) | (dt.minute << 5) | (dt.second // 2)
    return date, time, 0x80


def make_set(name, attr, first_cluster, data_len, valid_len, nofat, mtime,
             upcase, is_dir=False):
    raw16 = name.encode("utf-16le")
    units = list(struct.unpack("<%dH" % (len(raw16) // 2), raw16))
    nlen = len(units)
    nent = (nlen + 14) // 15
    dcount = 2 + nent
    file_e = bytearray(32)
    file_e[0] = 0x85
    file_e[1] = dcount - 1
    struct.pack_into("<H", file_e, 4, attr)
    date, tm, tz = unix_to_exfat(mtime)
    for off in (8, 12, 16):
        struct.pack_into("<H", file_e, off, tm)
        struct.pack_into("<H", file_e, off + 2, date)
    file_e[20] = 0
    file_e[21] = 0
    file_e[22] = tz
    file_e[23] = tz
    file_e[24] = tz
    stream = bytearray(32)
    stream[0] = 0xC0
    stream[1] = 0x03 if nofat else 0x01
    stream[3] = nlen
    struct.pack_into("<H", stream, 4, calc_hash(units, upcase))
    struct.pack_into("<Q", stream, 8, valid_len)
    struct.pack_into("<I", stream, 20, first_cluster)
    struct.pack_into("<Q", stream, 24, data_len)
    entries = [file_e, stream]
    for k in range(nent):
        ent = bytearray(32)
        ent[0] = 0xC1
        chunk = units[k * 15:(k + 1) * 15]
        for j, u in enumerate(chunk):
            struct.pack_into("<H", ent, 2 + j * 2, u)
        entries.append(ent)
    cs = calc_set_checksum(entries)
    struct.pack_into("<H", entries[0], 2, cs)
    return entries


def build(out, content_dir=None):
    mk = tool("mkfs.exfat")
    if not mk:
        raise SystemExit("mkfs.exfat not found (set EXFAT_TOOLS)")
    with tempfile.TemporaryDirectory() as td:
        base = os.path.join(td, "base.img")
        with open(base, "wb") as f:
            f.truncate(4 << 20)
        subprocess.run([mk, "-F", "-q", "-L", "TESTVOL", "-c", "4K", base],
                       check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        img = bytearray(open(base, "rb").read())

    bps = 1 << img[108]
    spc = 1 << img[109]
    fat_off = struct.unpack_from("<I", img, 80)[0] * bps
    heap_off = struct.unpack_from("<I", img, 88)[0] * bps
    cluster_count = struct.unpack_from("<I", img, 92)[0]
    root_cluster = struct.unpack_from("<I", img, 96)[0]

    def coff(c):
        return heap_off + (c - 2) * CLUSTER

    root = bytes(img[coff(root_cluster):coff(root_cluster) + CLUSTER])
    bitmap_cluster = bitmap_size = upcase_cluster = upcase_size = None
    for i in range(CLUSTER // 32):
        e = root[i * 32:(i + 1) * 32]
        if e[0] == 0x81:
            bitmap_cluster = struct.unpack_from("<I", e, 20)[0]
            bitmap_size = struct.unpack_from("<Q", e, 24)[0]
        elif e[0] == 0x82:
            upcase_cluster = struct.unpack_from("<I", e, 20)[0]
            upcase_size = struct.unpack_from("<Q", e, 24)[0]
    assert bitmap_cluster and upcase_cluster
    # read upcase table (FAT chain; clusters 3,4 on the default 4 MiB layout)
    up_raw = bytearray()
    c = upcase_cluster
    seen = set()
    while len(up_raw) < upcase_size:
        assert c not in seen
        seen.add(c)
        up_raw += img[coff(c):coff(c) + CLUSTER]
        nxt = struct.unpack_from("<I", img, fat_off + c * 4)[0] & 0x0FFFFFFF
        if nxt >= 0x0FFFFFF8:
            break
        c = nxt
    up_raw = bytes(up_raw[:upcase_size])
    upcase = list(range(65536))
    for i in range(0, len(up_raw) // 2):
        upcase[i] = struct.unpack_from("<H", up_raw, i * 2)[0]

    bitmap = bytearray(img[coff(bitmap_cluster):coff(bitmap_cluster) + bitmap_size])

    def alloc(c):
        assert 2 <= c <= cluster_count + 1
        idx = c - 2
        assert not (bitmap[idx // 8] & (1 << (idx % 8))), f"cluster {c} busy"
        bitmap[idx // 8] |= 1 << (idx % 8)

    def set_fat(c, nxt):
        struct.pack_into("<I", img, fat_off + c * 4, nxt)

    def put_chain(clusters, data, nofat=False):
        assert len(data) <= len(clusters) * CLUSTER
        for c in clusters:
            alloc(c)
        if not nofat:
            for a, b in zip(clusters, clusters[1:]):
                set_fat(a, b)
            set_fat(clusters[-1], 0xFFFFFFFF)
        padded = data + b"\0" * (len(clusters) * CLUSTER - len(data))
        for i, c in enumerate(clusters):
            img[coff(c):coff(c) + CLUSTER] = padded[i * CLUSTER:(i + 1) * CLUSTER]

    def emit(entries):
        raw = bytearray()
        def rec(es):
            for e in es:
                if isinstance(e, (bytes, bytearray)) and len(e) == 32:
                    raw.extend(e)
                elif isinstance(e, list):
                    rec(e)
                else:
                    raise TypeError(f"bad directory entry {type(e)}")
        rec(entries)
        return raw

    def write_dir(cluster, entries):
        raw = emit(entries)
        assert len(raw) <= CLUSTER
        img[coff(cluster):coff(cluster) + CLUSTER] = bytes(raw) + b"\0" * (CLUSTER - len(raw))

    # Layout: root uses 5; allocate sequentially, with fragmented big.bin
    subdir_cluster = 6
    deeper_cluster = 7
    alloc(subdir_cluster)
    set_fat(subdir_cluster, 0xFFFFFFFF)
    alloc(deeper_cluster)
    set_fat(deeper_cluster, 0xFFFFFFFF)

    hello = b"Hello from exFAT!\n"
    put_chain([8], hello, nofat=False)
    # contiguous 2-cluster file with NoFatChain (FAT entries left zero)
    contig = (b"CONTIGUOUS-EXFAT-" * 400)[:7000]
    put_chain([9, 10], contig, nofat=True)
    # fragmented FAT chain: 12 -> 25 -> 26
    big = bytes((i * 37 + 11) & 0xFF for i in range(10000))
    put_chain([12, 25, 26], big, nofat=False)
    # valid length 4096, data length 8192, second cluster filled with 0xAA
    put_chain([14, 15], b"V" * 4096 + b"\xaa" * 4096, nofat=True)
    empty = b""
    case_f = b"Case insensitive lookup works\n"
    put_chain([16], case_f, nofat=False)
    ro = b"read only file\n"
    put_chain([17], ro, nofat=False)
    unicode_content = "你好 exFAT 世界\n".encode("utf-8")
    put_chain([18], unicode_content, nofat=False)
    nested = b"nested file content\n"
    put_chain([19], nested, nofat=False)
    deep = b"deep file content\n"
    put_chain([20], deep, nofat=False)
    longname_content = b"long unicode filename\n"
    put_chain([21], longname_content, nofat=False)

    ts1 = 1741091696  # 2025-03-04 12:34:56 UTC
    ts2 = 1700000000  # 2023-11-14 22:13:20 UTC

    nested_entries = make_set("nested.txt", 0x20, 19, len(nested), len(nested), False, ts2, upcase)
    write_dir(deeper_cluster, [make_set("deep.txt", 0x20, 20, len(deep), len(deep), False, ts1, upcase)])
    write_dir(subdir_cluster, [
        make_set("deeper", 0x10, deeper_cluster, CLUSTER, CLUSTER, False, ts2, upcase, True),
        *nested_entries,
    ])

    root_sets = []
    root_sets += make_set("hello.txt", 0x20, 8, len(hello), len(hello), False, ts1, upcase)
    root_sets += make_set("contig.bin", 0x20, 9, len(contig), len(contig), True, ts1, upcase)
    root_sets += make_set("big.bin", 0x20, 12, len(big), len(big), False, ts2, upcase)
    root_sets += make_set("uninit.bin", 0x20, 14, 8192, 4096, True, ts1, upcase)
    root_sets += make_set("empty.txt", 0x20, 0, 0, 0, False, ts1, upcase)
    root_sets += make_set("CaseFile.TXT", 0x20, 16, len(case_f), len(case_f), False, ts1, upcase)
    root_sets += make_set("readonly.txt", 0x21, 17, len(ro), len(ro), False, ts1, upcase)
    root_sets += make_set("中文 文件.txt", 0x20, 18, len(unicode_content), len(unicode_content), False, ts1, upcase)
    root_sets += make_set("subdir", 0x10, subdir_cluster, CLUSTER, CLUSTER, False, ts2, upcase, True)
    root_sets += make_set("Long Unicode 文件名_测试_0123456789.txt", 0x20, 21, len(longname_content), len(longname_content), False, ts1, upcase)

    # Preserve system slots up to the first unused slot (slot 4) and append.
    start_slot = 0
    while start_slot * 32 < CLUSTER and root[start_slot * 32] != 0:
        start_slot += 1
    raw = bytearray(root)
    root_raw = emit(root_sets)
    pos = start_slot * 32 + len(root_raw)
    assert pos <= CLUSTER
    raw[start_slot * 32:start_slot * 32 + len(root_raw)] = root_raw
    img[coff(root_cluster):coff(root_cluster) + CLUSTER] = raw
    img[coff(bitmap_cluster):coff(bitmap_cluster) + bitmap_size] = bitmap
    with open(out, "wb") as f:
        f.write(img)
    print(f"wrote {out} ({len(img)} bytes)")


if __name__ == "__main__":
    out = sys.argv[1] if len(sys.argv) > 1 else "tests/images/exfat.img"
    build(out)
