#!/usr/bin/env python3
"""Generate the trickier qcow2 fixtures used by the write-path tests.

- qcow2_ext4_snap.img: QEMU-style snapshot table (inline entry, extra data
  24 bytes, id then name), current L1 and snapshot L1 sharing one L2 table,
  refcounts 2 on that L2 and on every data cluster.
- qcow2_sparse_l1.img: 1 GiB virtual disk with l1_size=2 and the second L1
  entry left at zero (legal sparse L1); only header/L1/refcount clusters exist.
- qcow2_ext4_snap_multi.img: three inline snapshots (extra 24/16/8)
  sharing the current L2 table, refcount 4.
- qcow2_full_512.img: 512-byte clusters, all 256 host clusters allocated
  (refcount 1), guest clusters 0..244 mapped; writing guest cluster 256 has
  to allocate a second refcount block.
- qcow2_multi_l1.img: 1 GiB virtual disk, l1_size=2, two different L2
  tables (one per L1 entry), an extra=8 snapshot sharing both; low cluster
  reads "A", the cluster at 512 MiB reads "B".
"""
import struct
import sys

from make_qcow2 import wrap, CS

COPied = 1 << 63
MASK = 0x00fffffffffffe00


def _set_rc_block(img, block_off, pairs):
    for ci, n in pairs.items():
        struct.pack_into(">H", img, block_off + ci * 2, n)


def snapshot(img, name=b"before", sid=b"snap", vm_state=4096):
    """Turn a wrapped image into one where a snapshot shares the L2 table."""
    b = bytearray(img)
    size = struct.unpack_from(">Q", b, 24)[0]
    l1_size = struct.unpack_from(">I", b, 36)[0]
    l1_off = struct.unpack_from(">Q", b, 40)[0]
    rc_off = struct.unpack_from(">Q", b, 48)[0]

    l1 = [struct.unpack_from(">Q", b, l1_off + 8 * i)[0] for i in range(l1_size)]
    l2_off = l1[0] & MASK
    l2 = [struct.unpack_from(">Q", b, l2_off + 8 * i)[0] for i in range(CS // 8)]
    data_clusters = [(l2[i] & MASK) // CS for i in range(CS // 8) if l2[i] & MASK]

    # Current L1 entries lose COPIED: the table is shared with the snapshot.
    for i in range(l1_size):
        if l1[i] & MASK:
            struct.pack_into(">Q", b, l1_off + 8 * i, l1[i] & MASK)

    snap_l1_off = len(b)
    b += bytes(CS)  # snapshot L1 table
    struct.pack_into(">Q", b, snap_l1_off, l2_off)

    snap_hdr_off = len(b)
    blk = bytearray(CS)
    struct.pack_into(">Q", blk, 0, snap_l1_off)
    struct.pack_into(">I", blk, 8, l1_size)
    struct.pack_into(">H", blk, 12, len(sid))
    struct.pack_into(">H", blk, 14, len(name))
    struct.pack_into(">I", blk, 16, 1700000000)
    struct.pack_into(">I", blk, 32, vm_state)
    struct.pack_into(">I", blk, 36, 24)
    struct.pack_into(">Q", blk, 40, vm_state)
    struct.pack_into(">Q", blk, 48, size)
    blk[64:64 + len(sid)] = sid
    blk[64 + len(sid):64 + len(sid) + len(name)] = name
    b += blk

    rc_blk = struct.unpack_from(">Q", b, rc_off)[0] & MASK
    pairs = {}
    # QEMU clears COPIED on shared L2 entries when the refcount goes above 1.
    for i in range(CS // 8):
        e = struct.unpack_from(">Q", b, l2_off + 8 * i)[0]
        if e & MASK:
            struct.pack_into(">Q", b, l2_off + 8 * i, e & MASK)
    pairs[l2_off // CS] = 2
    for ci in data_clusters:
        pairs[ci] = 2
    pairs[snap_l1_off // CS] = 1
    pairs[snap_hdr_off // CS] = 1
    _set_rc_block(b, rc_blk, pairs)
    struct.pack_into(">I", b, 60, 1)
    struct.pack_into(">Q", b, 64, snap_hdr_off)
    return bytes(b)


def sparse_l1(size=1 << 30):
    l1_off = CS
    rc_tbl = 2 * CS
    rc_blk = 3 * CS
    out = bytearray(4 * CS)
    hdr = struct.pack(">4sIQIIQIIQQIIQ", b"QFI\xfb", 2, 0, 0, 16, size, 0,
                      2, l1_off, rc_tbl, 1, 0, 0)
    out[0:len(hdr)] = hdr
    struct.pack_into(">Q", out, rc_tbl, rc_blk)
    _set_rc_block(out, rc_blk, {0: 1, 1: 1, 2: 1, 3: 1})
    return bytes(out)


def full_512():
    cs = 512
    size = 8 << 20
    l1_size = 256
    nhost = 256
    l1_off = cs
    l2_base = 5
    data_base = 9
    rc_tbl = 253
    rc_blk = 254
    out = bytearray(nhost * cs)
    hdr = struct.pack(">4sIQIIQIIQQIIQ", b"QFI\xfb", 2, 0, 0, 9, size, 0,
                      l1_size, l1_off, rc_tbl * cs, 1, 0, 0)
    out[0:len(hdr)] = hdr
    guest = 0
    for li in range(4):
        l2_off = (l2_base + li) * cs
        struct.pack_into(">Q", out, l1_off + 8 * li, l2_off | COPied)
        for slot in range(64):
            if guest >= 245:
                break
            host = data_base + guest if guest < 244 else 255
            struct.pack_into(">Q", out, l2_off + 8 * slot, host * cs | COPied)
            guest += 1
    struct.pack_into(">Q", out, rc_tbl * cs, rc_blk * cs)
    _set_rc_block(out, rc_blk * cs, {i: 1 for i in range(nhost)})
    return bytes(out)


def multi_snapshot(img, specs):
    """Three snapshots stored inline, all sharing the current L2 table."""
    b = bytearray(img)
    size = struct.unpack_from(">Q", b, 24)[0]
    l1_size = struct.unpack_from(">I", b, 36)[0]
    l1_off = struct.unpack_from(">Q", b, 40)[0]
    rc_off = struct.unpack_from(">Q", b, 48)[0]
    l1 = [struct.unpack_from(">Q", b, l1_off + 8 * i)[0] & MASK
          for i in range(l1_size)]
    l2_off = l1[0]
    for i in range(l1_size):
        struct.pack_into(">Q", b, l1_off + 8 * i, l1[i])
    l2 = [struct.unpack_from(">Q", b, l2_off + 8 * i)[0] for i in range(CS // 8)]
    data_clusters = [(l2[i] & MASK) // CS for i in range(CS // 8) if l2[i] & MASK]
    for i in range(CS // 8):
        e = struct.unpack_from(">Q", b, l2_off + 8 * i)[0]
        if e & MASK:
            struct.pack_into(">Q", b, l2_off + 8 * i, e & MASK)

    snap_l1_offsets = []
    for _ in specs:
        off = len(b)
        b += bytes(CS)
        for i in range(l1_size):
            struct.pack_into(">Q", b, off + 8 * i, l1[i])
        snap_l1_offsets.append(off)

    hdr_start = len(b)
    b += bytes(CS)
    pos = hdr_start
    for (name, sid, vm, extra, header_vm), l1s in zip(specs, snap_l1_offsets):
        pos = (pos + 7) & ~7
        struct.pack_into(">Q", b, pos, l1s)
        struct.pack_into(">I", b, pos + 8, l1_size)
        struct.pack_into(">H", b, pos + 12, len(sid))
        struct.pack_into(">H", b, pos + 14, len(name))
        struct.pack_into(">I", b, pos + 16, 1700000000)
        struct.pack_into(">I", b, pos + 32, header_vm)
        struct.pack_into(">I", b, pos + 36, extra)
        if extra >= 8:
            struct.pack_into(">Q", b, pos + 40, vm)
        if extra >= 16:
            struct.pack_into(">Q", b, pos + 48, size)
        if extra >= 24:
            struct.pack_into(">Q", b, pos + 56, 0)
        id_off = pos + 40 + extra
        struct.pack_into(">%ds" % len(sid), b, id_off, sid)
        struct.pack_into(">%ds" % len(name), b, id_off + len(sid), name)
        pos = id_off + len(sid) + len(name)

    rc_blk = struct.unpack_from(">Q", b, rc_off)[0] & MASK
    pairs = {l2_off // CS: len(specs) + 1}
    for ci in data_clusters:
        pairs[ci] = len(specs) + 1
    for off in snap_l1_offsets:
        pairs[off // CS] = 1
    pairs[hdr_start // CS] = 1
    _set_rc_block(b, rc_blk, pairs)
    struct.pack_into(">I", b, 60, len(specs))
    struct.pack_into(">Q", b, 64, hdr_start)
    return bytes(b)


def multi_l1():
    cs = 65536
    size = 1 << 30
    l1_off = cs
    l2a = 2 * cs
    l2b = 3 * cs
    da = 4 * cs
    db = 5 * cs
    rc_tbl = 6 * cs
    rc_blk = 7 * cs
    snap_l1 = 8 * cs
    snap_hdr = 9 * cs
    out = bytearray(10 * cs)
    hdr = struct.pack(">4sIQIIQIIQQIIQ", b"QFI\xfb", 2, 0, 0, 16, size, 0,
                      2, l1_off, rc_tbl, 1, 1, snap_hdr)
    out[0:len(hdr)] = hdr
    struct.pack_into(">Q", out, l1_off, l2a)
    struct.pack_into(">Q", out, l1_off + 8, l2b)
    struct.pack_into(">Q", out, l2a, da)
    struct.pack_into(">Q", out, l2b, db)
    out[da:da + cs] = b"A" * cs
    out[db:db + cs] = b"B" * cs
    struct.pack_into(">Q", out, snap_l1, l2a)
    struct.pack_into(">Q", out, snap_l1 + 8, l2b)
    # inline snapshot entry: extra=8, header vm_state=0, large vm_state=4096
    struct.pack_into(">Q", out, snap_hdr, snap_l1)
    struct.pack_into(">I", out, snap_hdr + 8, 2)
    struct.pack_into(">H", out, snap_hdr + 12, 4)   # id "snap"
    struct.pack_into(">H", out, snap_hdr + 14, 6)   # name "legacy"
    struct.pack_into(">I", out, snap_hdr + 16, 1700000000)
    struct.pack_into(">I", out, snap_hdr + 36, 8)
    struct.pack_into(">Q", out, snap_hdr + 40, 4096)
    struct.pack_into(">4s", out, snap_hdr + 48, b"snap")
    struct.pack_into(">6s", out, snap_hdr + 52, b"legacy")
    struct.pack_into(">Q", out, rc_tbl, rc_blk)
    _set_rc_block(out, rc_blk, {
        0: 1, 1: 1, rc_tbl // cs: 1, rc_blk // cs: 1,
        snap_l1 // cs: 1, snap_hdr // cs: 1,
        l2a // cs: 2, l2b // cs: 2, da // cs: 2, db // cs: 2,
    })
    return bytes(out)


def main():
    root = __file__.rsplit("/", 1)[0]
    raw = open(f"{root}/images/ext4_inline.img", "rb").read()
    open(f"{root}/images/qcow2_ext4_snap.img", "wb").write(snapshot(wrap(raw)))
    multi = multi_snapshot(wrap(raw), [
        (b"before", b"snap", 4096, 24, 4096),
        (b"legacy", b"old", 8192, 16, 0),
        (b"ancient", b"old8", 2048, 8, 0),
    ])
    open(f"{root}/images/qcow2_ext4_snap_multi.img", "wb").write(multi)
    open(f"{root}/images/qcow2_sparse_l1.img", "wb").write(sparse_l1())
    open(f"{root}/images/qcow2_full_512.img", "wb").write(full_512())
    open(f"{root}/images/qcow2_multi_l1.img", "wb").write(multi_l1())
    print("wrote qcow2_ext4_snap.img, qcow2_ext4_snap_multi.img, "
          "qcow2_sparse_l1.img, qcow2_full_512.img, qcow2_multi_l1.img")


if __name__ == "__main__":
    main()
