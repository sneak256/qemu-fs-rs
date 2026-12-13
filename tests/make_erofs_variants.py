#!/usr/bin/env python3
"""Derive two EROFS variants from tests/images/erofs_lz4.img.

* erofs_lz4_no0pad.img -- same content, but without FEATURE_INCOMPAT_LZ4_0PADDING:
  every compressed pcluster is stored left-aligned at the start of its block with
  zeros behind it, which is how a no-0padding producer lays data out.  A legal
  LZ4 stream ends with a literal run, so a decoder that keeps parsing the tail
  zeros as another token fails with "invalid lz4 match offset".
* erofs_lz4_0pad_over.img -- the same over-long streams behind a 0padding
  superblock: a strict decoder must refuse them, so the strict branch gets its
  own regression coverage.
* erofs_compact_14bit.img -- big.bin's map header claims 16 KiB logical clusters
  while COMPACTED_2B is still set.  The kernel only accepts 2-byte compact
  indexes with 4 KiB clusters, so this image is invalid and must be refused.

Both variants keep the superblock checksum valid.
"""
import struct
import sys

BS = 4096


def crc32c(data, crc=0xFFFFFFFF):
    for byte in data:
        crc ^= byte
        for _ in range(8):
            crc = (crc >> 1) ^ (0x82F63B78 if crc & 1 else 0)
    return crc & 0xFFFFFFFF


def u16(b, off):
    return struct.unpack_from("<H", b, off)[0]


def u32(b, off):
    return struct.unpack_from("<I", b, off)[0]


def u64(b, off):
    return struct.unpack_from("<Q", b, off)[0]


def inode(b, nid, meta):
    off = meta * BS + nid * 32
    fmt = u16(b, off)
    version = fmt & 1
    isize = 32 if version == 0 else 64
    xic = u16(b, off + 2)
    xs = 0 if xic == 0 else 12 + 4 * (xic - 1)
    return {
        "nid": nid,
        "off": off,
        "isize": isize,
        "xattr": xs,
        "layout": (fmt >> 1) & 7,
        "mode": u16(b, off + 4),
        "size": u32(b, off + 8) if version == 0 else u64(b, off + 8),
    }


def dir_entries(b, ino, meta):
    """Flat/inline directory only; compressed directories are unexpected here."""
    assert ino["layout"] in (0, 2), f"directory nid {ino['nid']} is compressed"
    data = bytearray(ino["size"])
    nblocks = (ino["size"] + BS - 1) // BS
    disk_blocks = nblocks - 1 if ino["layout"] == 2 else nblocks
    rawa = u32(b, ino["off"] + 0x10)
    data[: disk_blocks * BS] = b[rawa * BS : rawa * BS + disk_blocks * BS]
    if ino["layout"] == 2:
        tail = ino["size"] - disk_blocks * BS
        inline = ino["off"] + ino["isize"] + ino["xattr"]
        data[disk_blocks * BS :] = b[inline : inline + tail]
    out = []
    base = 0
    while base < len(data):
        blk = data[base : min(base + BS, len(data))]
        if len(blk) < 12:
            break
        nameoff = u16(blk, 8)
        count = nameoff // 12
        for i in range(count):
            de = blk[i * 12 : (i + 1) * 12]
            nid = u64(de, 0)
            noff = u16(de, 8)
            nend = u16(blk, (i + 1) * 12 + 8) if i + 1 < count else len(blk)
            name = bytes(blk[noff:nend]).decode("utf-8", "replace")
            if name not in (".", ".."):
                out.append((name, nid))
        base += BS
    return out


def compressed_pblks(b, ino):
    """Collect every HEAD/PLAIN pcluster block of a compressed inode."""
    map_off = (ino["off"] + ino["isize"] + ino["xattr"] + 7) // 8 * 8
    advise = u16(b, map_off + 4)
    clusterbits = 12 + (b[map_off + 7] & 7)
    cs = 1 << clusterbits
    total = (ino["size"] + cs - 1) // cs
    out = []
    if ino["layout"] == 1:
        idx = map_off + 16
        for lcn in range(total):
            e = b[idx + lcn * 8 : idx + lcn * 8 + 8]
            adv = u16(e, 0)
            if adv & 3 != 2:
                out.append(u32(e, 4))
        return out
    assert ino["layout"] == 3
    ebase = map_off + 8
    c4 = (32 - ebase % 32) // 4
    if c4 == 8:
        c4 = 0
    c2 = ((total - c4) // 16) * 16 if advise & 1 and c4 < total else 0

    def entry(lcn):
        if lcn < c4:
            pos, shift = ebase + lcn * 4, 2
        else:
            l = lcn - c4
            if l < c2:
                pos, shift = ebase + c4 * 4 + l * 2, 1
            else:
                pos, shift = ebase + c4 * 4 + c2 * 2 + (l - c2) * 4, 2
        pack = pos // (32 if shift == 1 else 8) * (32 if shift == 1 else 8)
        i = (pos - pack) // (1 << shift)
        bits = (14 if shift == 1 else 16) * i
        v = u32(b, pack + bits // 8) >> (bits & 7)
        lo = v & ((1 << clusterbits) - 1)
        typ = (v >> clusterbits) & 3
        base = u32(b, pack + (32 if shift == 1 else 8) - 4)
        if typ == 2:
            return typ, 0
        nblk = 1
        for j in range(i):
            bits2 = (14 if shift == 1 else 16) * j
            v2 = u32(b, pack + bits2 // 8) >> (bits2 & 7)
            if (v2 >> clusterbits) & 3 != 2:
                nblk += 1
        return typ, base + nblk

    for lcn in range(total):
        typ, pblk = entry(lcn)
        if typ != 2:
            out.append(pblk)
    return out


def fix_sb_checksum(b):
    if u32(b, 1024 + 0x08) & 1 == 0:
        return
    base = 1024
    region = bytearray(b[base : base + BS - 1024])
    region[0x04:0x08] = b"\0\0\0\0"
    csum = crc32c(bytes(region), 0xFFFFFFFF)
    struct.pack_into("<I", b, base + 0x04, csum)


def walk(b, meta, root):
    seen, stack, out = {root}, [root], []
    while stack:
        ino = inode(b, stack.pop(), meta)
        out.append(ino)
        if ino["mode"] & 0o170000 != 0o040000:
            continue
        for _, nid in dir_entries(b, ino, meta):
            if nid not in seen:
                seen.add(nid)
                stack.append(nid)
    return out


def lz4_zeros(n):
    """LZ4 block decoding to n zero bytes (one literal plus one long match)."""
    assert n >= 20
    out = bytearray([0x1F, 0x00, 0x01, 0x00])
    rest = n - 1 - 4 - 15
    while rest >= 255:
        out.append(255)
        rest -= 255
    out.append(rest)
    return bytes(out)


def lz4_literals(byte, n):
    """LZ4 block decoding to n copies of one byte (single literal run)."""
    out = bytearray([0xF0 if n >= 15 else n << 4])
    if n >= 15:
        rest = n - 15
        while rest >= 255:
            out.append(255)
            rest -= 255
        out.append(rest)
    out += bytes([byte]) * n
    return bytes(out)


def main():
    src = "tests/images/erofs_lz4.img"
    if len(sys.argv) > 1:
        src = sys.argv[1]
    b = bytearray(open(src, "rb").read())
    meta = u32(b, 1024 + 0x28)
    root = u16(b, 1024 + 0x0e)
    inodes = walk(b, meta, root)
    pblks = set()
    for ino in inodes:
        if ino["layout"] in (1, 3):
            pblks.update(compressed_pblks(b, ino))
    print(f"{len(inodes)} inodes, {len(pblks)} compressed pclusters")

    # 1) no-0padding variant: move each stream to the block start.
    no0 = bytearray(b)
    for pblk in sorted(pblks):
        blk = bytes(no0[pblk * BS : (pblk + 1) * BS])
        lead = len(blk) - len(blk.lstrip(b"\0"))
        if lead == 0:
            print(f"  pcluster {pblk}: already left-aligned")
        no0[pblk * BS : (pblk + 1) * BS] = blk[lead:] + bytes(lead)
    flags = u32(no0, 1024 + 0x50)
    struct.pack_into("<I", no0, 1024 + 0x50, flags & ~1)
    fix_sb_checksum(no0)
    open("tests/images/erofs_lz4_no0pad.img", "wb").write(no0)
    print("wrote erofs_lz4_no0pad.img (feature_incompat=0x%x)" % u32(no0, 1024 + 0x50))

    # 2) invalid 16 KiB-cluster compact inode.
    bad = bytearray(b)
    target = next(i for i in inodes if i["size"] == 9000)
    map_off = (target["off"] + target["isize"] + target["xattr"] + 7) // 8 * 8
    bad[map_off + 7] = (bad[map_off + 7] & ~7) | 2
    fix_sb_checksum(bad)
    open("tests/images/erofs_compact_14bit.img", "wb").write(bad)
    print(f"wrote erofs_compact_14bit.img (nid {target['nid']} -> 16 KiB clusters)")

    # 3) no-0padding streams that decode past the requested extent: legacy
    #    producers compressed the whole input block into the pcluster, so a
    #    4 KiB file can hide an 8 KiB stream.  safe-partial decoding in the
    #    kernel truncates at the requested length instead of failing.
    over = bytearray(no0)
    big = next(i for i in inodes if i["size"] == 9000)
    nested = next(i for i in inodes if i["size"] == 5000)
    zb = compressed_pblks(over, big)[0]
    ab = compressed_pblks(over, nested)[0]
    struct.pack_into("<I", over, big["off"] + 8, 4096)
    struct.pack_into("<I", over, nested["off"] + 8, 100)
    zs = lz4_zeros(8192)
    over[zb * BS : zb * BS + len(zs)] = zs
    over[zb * BS + len(zs) : (zb + 1) * BS] = bytes(BS - len(zs))
    als = lz4_literals(ord("A"), 200)
    over[ab * BS : ab * BS + len(als)] = als
    over[ab * BS + len(als) : (ab + 1) * BS] = bytes(BS - len(als))
    fix_sb_checksum(over)
    open("tests/images/erofs_lz4_no0pad_over.img", "wb").write(over)
    print("wrote erofs_lz4_no0pad_over.img (nid %d 4 KiB file, nid %d 100-byte file)"
          % (big["nid"], nested["nid"]))

    # 4) same over-long streams with 0padding still enabled: without
    #    partial_decoding a strict decoder must reject them, which is what the
    #    kernel's LZ4_decompress_safe() does.
    pad = bytearray(b)
    big2 = next(i for i in inodes if i["size"] == 9000)
    nested2 = next(i for i in inodes if i["size"] == 5000)
    pz = compressed_pblks(pad, big2)[0]
    pa = compressed_pblks(pad, nested2)[0]
    struct.pack_into("<I", pad, big2["off"] + 8, 4096)
    struct.pack_into("<I", pad, nested2["off"] + 8, 100)
    zt = lz4_zeros(8192)
    pad[pz * BS : (pz + 1) * BS] = bytes(BS - len(zt)) + zt
    at = lz4_literals(ord("A"), 200)
    pad[pa * BS : (pa + 1) * BS] = bytes(BS - len(at)) + at
    fix_sb_checksum(pad)
    open("tests/images/erofs_lz4_0pad_over.img", "wb").write(pad)
    print("wrote erofs_lz4_0pad_over.img (0padding, over-long match + literal)")


if __name__ == "__main__":
    main()
