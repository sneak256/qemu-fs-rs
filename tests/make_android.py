#!/usr/bin/env python3
"""Build small Android sparse / Android super LP test fixtures.

Run from anywhere: ``python3 tests/make_android.py``.
All fixtures are deterministic and written next to the other tests/images.
"""
import hashlib
import os
import struct
import sys
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))
IMG = os.path.join(HERE, "images")
BLK = 4096
SPARSE_MAGIC = 0xED26FF3A
CHUNK_RAW = 0xCAC1
CHUNK_FILL = 0xCAC2
CHUNK_DONT_CARE = 0xCAC3
CHUNK_CRC32 = 0xCAC4


def pat(n, seed=0):
    return bytes(((i * 37 + seed * 53 + (i >> 3) * 11) & 0xFF) for i in range(n))


def pack_sparse(blk_sz, chunks):
    """chunks: list of (kind, blocks, payload). payload is bytes for RAW,
    4-byte pattern for FILL, 4-byte checksum for CRC32, None otherwise.
    Returns (sparse_bytes, expanded_raw_bytes)."""
    out = bytearray()
    raw = bytearray()
    total_blks = 0
    for kind, blocks, payload in chunks:
        if kind == CHUNK_RAW:
            data = payload
            assert len(data) == blocks * blk_sz, (len(data), blocks * blk_sz)
            total_sz = 12 + len(data)
            out += struct.pack("<HHII", kind, 0, blocks, total_sz) + data
            raw += data
            total_blks += blocks
        elif kind == CHUNK_FILL:
            assert len(payload) == 4
            out += struct.pack("<HHII", kind, 0, blocks, 16) + payload
            raw += payload * (blocks * blk_sz // 4)
            total_blks += blocks
        elif kind == CHUNK_DONT_CARE:
            out += struct.pack("<HHII", kind, 0, blocks, 12)
            raw += b"\0" * (blocks * blk_sz)
            total_blks += blocks
        elif kind == CHUNK_CRC32:
            assert blocks == 0 and len(payload) == 4
            out += struct.pack("<HHII", kind, 0, 0, 16) + payload
        else:
            raise ValueError(kind)
    checksum = zlib.crc32(bytes(raw)) & 0xFFFFFFFF
    hdr = struct.pack(
        "<IHHHHIIII",
        SPARSE_MAGIC, 1, 0, 28, 12, blk_sz, total_blks, len(chunks), checksum,
    )
    return hdr + bytes(out), bytes(raw)


def sparse_scan(raw, blk_sz=BLK, with_crc_after_first=False):
    """Encode a flat image: nonzero runs -> RAW, zero runs -> DONT_CARE."""
    assert len(raw) % blk_sz == 0
    blocks = [raw[i:i + blk_sz] for i in range(0, len(raw), blk_sz)]
    chunks = []
    i = 0
    inserted_crc = False
    while i < len(blocks):
        zero = blocks[i] == b"\0" * blk_sz
        j = i + 1
        while j < len(blocks) and (blocks[j] == b"\0" * blk_sz) == zero:
            j += 1
        if zero:
            chunks.append((CHUNK_DONT_CARE, j - i, None))
        else:
            chunks.append((CHUNK_RAW, j - i, b"".join(blocks[i:j])))
            if with_crc_after_first and not inserted_crc:
                # CRC of output up to this point (the reader treats it as a
                # skipped metadata chunk; the header checksum covers the image).
                chunks.append((CHUNK_CRC32, 0, struct.pack("<I", 0x12345678)))
                inserted_crc = True
        i = j
    return pack_sparse(blk_sz, chunks)


# ---------------------------------------------------------------- LP/super
LP_RESERVED = 4096
LP_GEOM_SIZE = 4096
LP_GEOM_MAGIC = 0x616C4467
LP_HEADER_MAGIC = 0x414C5030
LP_META_MAX = 4096
LP_SLOTS = 2
LP_LBS = 4096
LP_FIRST_LOGICAL_SECTOR = 2048
SUPER_SECTORS = 4096
SUPER_SIZE = SUPER_SECTORS * 512

ATTR_READONLY = 1 << 0
ATTR_SLOT_SUFFIXED = 1 << 1
ATTR_DISABLED = 1 << 3
GROUP_SLOT_SUFFIXED = 1 << 0


def geometry_bytes():
    g = bytearray(52)
    struct.pack_into("<II", g, 0, LP_GEOM_MAGIC, 52)
    struct.pack_into("<III", g, 40, LP_META_MAX, LP_SLOTS, LP_LBS)
    g[8:40] = hashlib.sha256(g).digest()
    return bytes(g) + b"\0" * (LP_GEOM_SIZE - len(g))


def pack_table_entries(entries, fmt, size):
    assert len(fmt) == size
    return b"".join(struct.pack(fmt, *e) for e in entries)


def metadata_blob(partitions, extents, groups, bdevs, minor=2):
    """entries: partitions=(name, attrs, first_ext, num_ext, group_idx),
    extents=(num_sectors, target_type, target_data, target_source),
    groups=(name, flags, max_size),
    bdevs=(first_logical_sector, alignment, alignment_offset, size,
           partition_name, flags)."""
    pt = b"".join(
        struct.pack("<36sIIII", n.encode().ljust(36, b"\0"), a, f, num, g)
        for n, a, f, num, g in partitions
    )
    et = b"".join(struct.pack("<QIQI", *e) for e in extents)
    gt = b"".join(
        struct.pack("<36sIQ", n.encode().ljust(36, b"\0"), fl, mx)
        for n, fl, mx in groups
    )
    bt = b"".join(
        struct.pack("<QIIQ36sI", *d[:5], d[5] if len(d) > 5 else 0)
        for d in [
            (d[0], d[1], d[2], d[3], d[4].encode().ljust(36, b"\0"), d[5])
            for d in bdevs
        ]
    )
    po = 0
    eo = po + len(pt)
    go = eo + len(et)
    bo = go + len(gt)
    tables = pt + et + gt + bt
    header_size = 128 if minor < 2 else 256
    header = bytearray(header_size)
    struct.pack_into("<IHHI", header, 0, LP_HEADER_MAGIC, 10, minor, header_size)
    struct.pack_into("<I", header, 44, len(tables))
    header[48:80] = hashlib.sha256(tables).digest()
    struct.pack_into("<III", header, 80, po, len(partitions), 52)
    struct.pack_into("<III", header, 92, eo, len(extents), 24)
    struct.pack_into("<III", header, 104, go, len(groups), 48)
    struct.pack_into("<III", header, 116, bo, len(bdevs), 64)
    header[12:44] = hashlib.sha256(header).digest()
    return bytes(header) + tables


def build_super(erofs_bytes):
    raw = bytearray(SUPER_SIZE)
    # system_a: EROFS image at sector 2048, 128 sectors (64 KiB).
    system_len = 128
    sys_off = 2048 * 512
    sys_data = erofs_bytes + b"\0" * (system_len * 512 - len(erofs_bytes))
    raw[sys_off:sys_off + len(sys_data)] = sys_data
    # vendor_a: linear 20 sectors @2304, linear 8 sectors @2500, zero 4.
    v1 = (b"VENDOR-A-EXTENT-1|" * 6000)[:20 * 512]
    v2 = pat(8 * 512, seed=7)
    raw[2304 * 512:2304 * 512 + len(v1)] = v1
    raw[2500 * 512:2500 * 512 + len(v2)] = v2
    # slot 1 metadata data: 4 sectors @2600.
    s1 = (b"SLOT-B-SLOTP!|" * 300)[:4 * 512]
    raw[2600 * 512:2600 * 512 + len(s1)] = s1

    bdev = (LP_FIRST_LOGICAL_SECTOR, 1 << 20, 0, SUPER_SIZE, "super", 0)
    slot0 = metadata_blob(
        partitions=[
            ("system_a", ATTR_READONLY, 0, 1, 0),
            ("vendor_a", 0, 1, 3, 1),
        ],
        extents=[
            (128, 0, 2048, 0),
            (20, 0, 2304, 0),
            (8, 0, 2500, 0),
            (4, 1, 0, 0),
        ],
        groups=[("default", 0, 0), ("qti_dynamic_partitions_a", 0, 0)],
        bdevs=[bdev],
        minor=2,
    )
    slot1 = metadata_blob(
        partitions=[("slotp", ATTR_READONLY | ATTR_SLOT_SUFFIXED, 0, 1, 0)],
        extents=[(4, 0, 2600, 0)],
        groups=[("slotgrp", GROUP_SLOT_SUFFIXED, 0)],
        bdevs=[bdev],
        minor=2,
    )
    geom = geometry_bytes()
    base = LP_RESERVED + LP_GEOM_SIZE * 2
    meta_region = LP_META_MAX * LP_SLOTS

    def put_meta(slot, blob, backup):
        off = base + (meta_region if backup else 0) + slot * LP_META_MAX
        assert len(blob) <= LP_META_MAX
        raw[off:off + len(blob)] = blob

    for slot, blob in ((0, slot0), (1, slot1)):
        put_meta(slot, blob, False)
        put_meta(slot, blob, True)
    raw[LP_RESERVED:LP_RESERVED + LP_GEOM_SIZE] = geom
    raw[LP_RESERVED + LP_GEOM_SIZE:LP_RESERVED + LP_GEOM_SIZE * 2] = geom
    assert base + meta_region * 2 <= LP_FIRST_LOGICAL_SECTOR * 512
    return bytes(raw)


def main():
    os.makedirs(IMG, exist_ok=True)
    erofs = open(os.path.join(IMG, "erofs.img"), "rb").read()
    assert len(erofs) <= 128 * 512 and len(erofs) % BLK == 0

    # 1) sparse wrapper with RAW, FILL, DONT_CARE chunks.
    b0, b1 = pat(BLK, 1), pat(BLK, 2)
    b6, b7 = pat(BLK, 6), pat(BLK, 7)
    chunks = [
        (CHUNK_RAW, 1, b0),
        (CHUNK_RAW, 1, b1),
        (CHUNK_FILL, 2, b"\xde\xad\xbe\xef"),
        (CHUNK_DONT_CARE, 2, None),
        (CHUNK_RAW, 2, b6 + b7),
        (CHUNK_FILL, 1, b"\x01\x23\x45\x67"),
        (CHUNK_DONT_CARE, 3, None),
    ]
    sp, expanded = pack_sparse(BLK, chunks)
    open(os.path.join(IMG, "android_sparse.img"), "wb").write(sp)
    open(os.path.join(IMG, "android_sparse.raw"), "wb").write(expanded)

    # 2) a tiny sparse file with a CRC32 metadata chunk in the middle.
    c0, c2 = pat(BLK, 11), pat(BLK, 12)
    crc = zlib.crc32(c0) & 0xFFFFFFFF
    chunks2 = [
        (CHUNK_RAW, 1, c0),
        (CHUNK_CRC32, 0, struct.pack("<I", crc)),
        (CHUNK_DONT_CARE, 1, None),
        (CHUNK_RAW, 1, c2),
    ]
    sp2, expanded2 = pack_sparse(BLK, chunks2)
    open(os.path.join(IMG, "android_sparse_crc.img"), "wb").write(sp2)
    open(os.path.join(IMG, "android_sparse_crc.raw"), "wb").write(expanded2)

    # 3) sparse-wrapped EROFS filesystem.
    sp_erofs, expanded_erofs = sparse_scan(erofs)
    assert expanded_erofs == erofs
    open(os.path.join(IMG, "erofs_sparse.img"), "wb").write(sp_erofs)

    # 4) Android super image with two metadata slots, split extents, zero
    # extent, and slot-suffixed metadata in slot 1.
    super_raw = build_super(erofs)
    open(os.path.join(IMG, "super.img"), "wb").write(super_raw)
    sp_super, expanded_super = sparse_scan(super_raw)
    assert expanded_super == super_raw
    open(os.path.join(IMG, "super_sparse.img"), "wb").write(sp_super)

    print("wrote:")
    for name in (
        "android_sparse.img", "android_sparse.raw",
        "android_sparse_crc.img", "android_sparse_crc.raw",
        "erofs_sparse.img", "super.img", "super_sparse.img",
    ):
        p = os.path.join(IMG, name)
        print(f"  {name}: {os.path.getsize(p)} bytes")


if __name__ == "__main__":
    main()