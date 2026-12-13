#!/usr/bin/env python3
"""Wrap a raw image in a minimal QCOW2 v2 container (read-only fixture).

Only nonzero 64 KiB clusters are stored; unallocated clusters read back as
zeros, so the virtual device is byte-identical to the raw input while the
fixture stays small (ext4_inline.img -> 3 data clusters).
"""
import struct
import sys

CLUSTER_BITS = 16
CS = 1 << CLUSTER_BITS


def wrap(raw):
    size = len(raw)
    l1_off = CS
    l2_off = 2 * CS
    ref_off = 3 * CS
    data_off = 4 * CS
    l2 = bytearray(CS)
    data = bytearray()
    nclusters = (size + CS - 1) // CS
    for ci in range(nclusters):
        blk = raw[ci * CS:(ci + 1) * CS]
        if blk.count(0) == len(blk):
            continue
        if len(blk) < CS:
            blk = blk + bytes(CS - len(blk))
        struct.pack_into(">Q", l2, ci * 8, data_off + len(data) | (1 << 63))
        data += blk
    hdr = struct.pack(
        ">4sIQIIQIIQQIIQ",
        b"QFI\xfb", 2, 0, 0, CLUSTER_BITS, size, 0, 1, l1_off, ref_off, 1, 0, 0,
    )
    out = bytearray(data_off + len(data))
    out[0:len(hdr)] = hdr
    struct.pack_into(">Q", out, l1_off, l2_off | (1 << 63))
    out[l2_off:l2_off + CS] = l2
    out[data_off:] = data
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
