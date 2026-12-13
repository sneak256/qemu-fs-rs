#!/usr/bin/env python3
"""Wrap a raw image in a minimal, write-consistent QCOW2 v2 container.

64 KiB clusters, one L1 table, one L2 table, one refcount table cluster and
one refcount block; only nonzero data clusters are stored. Refcounts are
maintained so the image can be opened writable, grown and modified (the write
path in src/format/qcow2.rs relies on them for allocation and COW).
"""
import struct
import sys

CLUSTER_BITS = 16
CS = 1 << CLUSTER_BITS
COPied = 1 << 63


def wrap(raw):
    size = len(raw)
    nclusters = (size + CS - 1) // CS
    l1_off = CS
    l2_off = 2 * CS
    data_off = 3 * CS
    l2 = bytearray(CS)
    data = bytearray()
    data_clusters = []
    for ci in range(nclusters):
        blk = raw[ci * CS:(ci + 1) * CS]
        if blk.count(0) == len(blk):
            continue
        if len(blk) < CS:
            blk = blk + bytes(CS - len(blk))
        struct.pack_into(">Q", l2, ci * 8, data_off + len(data) | COPied)
        data_clusters.append(ci)
        data += blk

    rc_table_cluster = 3 + len(data_clusters)
    rc_block_cluster = rc_table_cluster + 1
    total_bytes = (rc_block_cluster + 1) * CS

    # refcounts: header, L1, L2, every data cluster, the refcount table and
    # the refcount block itself all belong to this image.
    rc = {}
    for ci in (0, 1, 2, rc_table_cluster, rc_block_cluster):
        rc[ci] = 1
    for i, _ in enumerate(data_clusters):
        rc[3 + i] = 1

    rc_block = bytearray(CS)
    for ci, n in rc.items():
        struct.pack_into(">H", rc_block, ci * 2, n)

    out = bytearray(total_bytes)
    hdr = struct.pack(
        ">4sIQIIQIIQQIIQ",
        b"QFI\xfb", 2, 0, 0, CLUSTER_BITS, size, 0, 1, l1_off,
        rc_table_cluster * CS, 1, 0, 0,
    )
    out[0:len(hdr)] = hdr
    struct.pack_into(">Q", out, l1_off, l2_off | COPied)
    out[l2_off:l2_off + CS] = l2
    out[data_off:data_off + len(data)] = data
    struct.pack_into(">Q", out, rc_table_cluster * CS, rc_block_cluster * CS)
    out[rc_block_cluster * CS: rc_block_cluster * CS + CS] = rc_block
    return out


def main():
    src = sys.argv[1] if len(sys.argv) > 1 else "tests/images/ext4_inline.img"
    dst = sys.argv[2] if len(sys.argv) > 2 else "tests/images/qcow2_ext4.img"
    raw = open(src, "rb").read()
    img = wrap(raw)
    open(dst, "wb").write(img)
    print(f"wrote {dst}: {len(img)} bytes for {len(raw)} virtual bytes")


if __name__ == "__main__":
    main()
