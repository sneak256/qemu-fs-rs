#!/usr/bin/env python3
"""Generate small APFS containers for the qemu-fs test-suite.

The unsealed test images are laid out from Apple's "Apple File System
Reference" (2020-06-22) and are meant to pass apfsprogs' apfsck.

Usage:
    python3 tests/make_apfs.py outdir       # writes apfs_basic.img, ...
"""
import hashlib
import os
import struct
import sys
import zlib

BS = 4096
NX_MAGIC = 0x4253584E
APFS_MAGIC = 0x42535041

OBJ_PHYSICAL = 0x40000000
OBJ_EPHEMERAL = 0x80000000
OBJ_VIRTUAL = 0
OT_NX = 0x01
OT_BTREE = 0x02
OT_BTREE_NODE = 0x03
OT_SPACEMAN = 0x05
OT_SPACEMAN_CIB = 0x07
OT_SPACEMAN_FREE_QUEUE = 0x09
OT_OMAP = 0x0B
OT_CHECKPOINT_MAP = 0x0C
OT_FS = 0x0D
OT_FSTREE = 0x0E
OT_BLOCKREFTREE = 0x0F
OT_SNAPMETATREE = 0x10
OT_REAPER = 0x11
OT_INTEGRITY_META = 0x1E
OT_FEXT_TREE = 0x1F

BTNODE_ROOT = 0x1
BTNODE_LEAF = 0x2
BTNODE_FIXED_KV_SIZE = 0x4
BTNODE_HASHED = 0x8
BTNODE_NOHEADER = 0x10

BTREE_ALLOW_GHOSTS = 0x04
BTREE_EPHEMERAL = 0x08
BTREE_PHYSICAL = 0x10
BTREE_KV_NONALIGNED = 0x40
BTREE_HASHED = 0x80
BTREE_NOHEADER = 0x100

APFS_FEATURE_HARDLINK_MAP_RECORDS = 0x2
APFS_FEATURE_VOLGRP_SYSTEM_INO_SPACE = 0x10
APFS_INCOMPAT_CASE_INSENSITIVE = 0x1
APFS_INCOMPAT_NORMALIZATION_INSENSITIVE = 0x8
APFS_INCOMPAT_SEALED_VOLUME = 0x20
APFS_FS_UNENCRYPTED = 0x1

T_EXTENT = 2
T_INODE = 3
T_XATTR = 4
T_DSTREAM_ID = 6
T_FILE_EXTENT = 8
T_DIR_REC = 9

INO_HAS_RSRC_FORK = 0x4000
INO_NO_RSRC_FORK = 0x8000
INO_HAS_UNCOMPRESSED_SIZE = 0x40000
INO_IS_SPARSE = 0x200

X_NAME = 4
X_DSTREAM = 8
X_SPARSE_BYTES = 13
XF_DO_NOT_COPY = 0x02
XF_CHILDREN_INHERIT = 0x08
XF_SYSTEM_FIELD = 0x20

XATTR_STREAM = 1
XATTR_EMBEDDED = 2
XATTR_FS_OWNED = 4

SYMLINK_EA = "com.apple.fs.symlink"
DECMPFS_EA = "com.apple.decmpfs"
RSRC_EA = "com.apple.ResourceFork"

DT_DIR = 4
DT_REG = 8
DT_LNK = 10

MODE_DIR = 0o040000
MODE_REG = 0o100000
MODE_LNK = 0o120000


def align8(x):
    return (x + 7) & ~7


def p16(v):
    return struct.pack("<H", v)


def p32(v):
    return struct.pack("<I", v)


def p64(v):
    return struct.pack("<Q", v)


def fletcher64(block):
    words = struct.unpack_from("<%dI" % (len(block) // 4), block, 0)
    s1 = 0
    s2 = 0
    for i, w in enumerate(words):
        if i < 2:
            w = 0
        s1 += w
        s2 += s1
    c1 = 0xFFFFFFFF - (s1 + s2) % 0xFFFFFFFF
    c2 = 0xFFFFFFFF - (s1 + c1) % 0xFFFFFFFF
    return (c2 << 32) | c1


_CRC32C_TABLE = None


def crc32c(crc, data):
    global _CRC32C_TABLE
    if _CRC32C_TABLE is None:
        tbl = []
        for i in range(256):
            c = i
            for _ in range(8):
                c = (c >> 1) ^ (0x82F63B78 if c & 1 else 0)
            tbl.append(c)
        _CRC32C_TABLE = tbl
    for b in data:
        crc = _CRC32C_TABLE[(crc ^ b) & 0xFF] ^ (crc >> 8)
    return crc & 0xFFFFFFFF


def dentry_hash(name, case_fold):
    h = 0xFFFFFFFF
    text = name.lower() if case_fold else name
    for ch in text:
        h = crc32c(h, struct.pack("<I", ord(ch)))
    return (h & 0x3FFFFF) << 10


def cpoint_desc_blocks(block_count):
    if block_count < 512 * 1024 // 4:
        return 8
    if block_count < 1024 * 1024 // 4:
        return 12
    if block_count < 50 * 1024 * 1024 // 4:
        off = (block_count - 1024 * 1024 // 4) // (512 * 1024 // 4)
        return 20 + 60 * off // 23
    return 280


def cpoint_data_blocks(block_count):
    if block_count < 4545:
        return 52
    if block_count < 13633:
        return 124
    if block_count < 36353:
        return 160 + 36 * ((block_count - 13633) // 4544)
    if block_count < 131777:
        return 308 + 4 * ((block_count - 36353) // 4544)
    if block_count < 262144:
        return 648 + 4 * ((block_count - 131777) // 4544)
    if block_count == 262144:
        return 992
    raise ValueError("unsupported container size for test builder")


def ip_fq_node_limit(chunks):
    ret = 3 * (chunks + 751) // 1127 - 1
    if ret == 2:
        ret = 3
    return ret


def main_fq_node_limit(blocks):
    if blocks < 0x40000:
        ret = 1 + (blocks - 1) // 4544
    elif blocks < 0x100000:
        ret = 116 + (blocks - 261281) // 2272
    else:
        ret = 512
    if ret == 2:
        ret = 3
    return ret


def set_header(buf, oid, otype, subtype, xid=1, checksum=True):
    struct.pack_into("<QQII", buf, 8, oid, xid, otype, subtype)
    if checksum:
        buf[0:8] = b"\0" * 8
        struct.pack_into("<Q", buf, 0, fletcher64(bytes(buf)))


def make_inode_val(parent_id, private_id, mode, mtime, uid=0, gid=0, nchildren=0,
                   nlink=1, internal_flags=0, bsd_flags=0, uncompressed_size=0,
                   xfields=()):
    out = bytearray()
    out += p64(parent_id) + p64(private_id)
    for _ in range(4):
        out += p64(mtime)
    out += p64(internal_flags)
    out += struct.pack("<i", nchildren if (mode & 0o170000) == MODE_DIR else nlink)
    out += p32(0) + p32(0) + p32(bsd_flags) + p32(uid) + p32(gid)
    out += p16(mode) + p16(0) + p64(uncompressed_size)
    blob = bytearray()
    descs = bytearray()
    for xt, xf, data in xfields:
        descs += struct.pack("<BBH", xt, xf, len(data))
        blob += data + b"\0" * (align8(len(data)) - len(data))
    out += p16(len(xfields)) + p16(len(blob)) + descs + blob
    return bytes(out)


def make_dstream_val(size, alloced_size):
    return p64(size) + p64(alloced_size) + p64(0) + p64(size) + p64(size)


def make_key_hdr(oid, typ):
    return p64(((typ & 0xF) << 60) | (oid & 0x0FFFFFFFFFFFFFFF))


def make_drec_key(parent_key, name, hashed, case_insensitive):
    raw = name.encode("utf-8") + b"\0"
    if hashed:
        h = dentry_hash(name, case_insensitive)
        return make_key_hdr(parent_key, T_DIR_REC) + p32(h | len(raw)) + raw
    return make_key_hdr(parent_key, T_DIR_REC) + p16(len(raw)) + raw


def make_drec_val(ino, dtype, mtime):
    return p64(ino) + p64(mtime) + p16(dtype)


def make_xattr_key(ino, name):
    raw = name.encode("utf-8") + b"\0"
    return make_key_hdr(ino, T_XATTR) + p16(len(raw)) + raw


def make_xattr_val_embedded(data, fs_owned=False):
    flags = XATTR_EMBEDDED | (XATTR_FS_OWNED if fs_owned else 0)
    return p16(flags) + p16(len(data)) + data


def make_xattr_val_stream(obj_id, size, alloced_size):
    dstream = p64(obj_id) + make_dstream_val(size, alloced_size)
    return p16(XATTR_STREAM) + p16(len(dstream)) + dstream


# --------------------------------------------------------------------------
# B-tree writer
# --------------------------------------------------------------------------

def plan_btree(entries, fixed, hashed):
    """Plan node grouping; returns (levels, stats).

    levels[0] is the list of leaf chunks; each chunk is a list of entries
    (key, val).  Higher levels hold placeholder (first_key, None) items.
    """
    def pack(items, is_root_ok=False):
        out = []
        cur = []
        for it in items:
            trial = cur + [it]
            if cur and not _node_fits([k for k, _ in trial], [len(v) for _, v in trial],
                                      is_root_ok, fixed):
                out.append(cur)
                cur = [it]
            else:
                cur = trial
        if cur:
            out.append(cur)
        return out

    if not entries:
        return [[]], dict(key_count=0, node_count=1, longest_key=0, longest_val=0)
    leaf_chunks = pack(entries)
    levels = [leaf_chunks]
    if len(leaf_chunks) == 1:
        return levels, dict(key_count=len(entries), node_count=1,
                            longest_key=max(len(k) for k, _ in entries),
                            longest_val=max(len(v) for _, v in entries))
    # parent levels
    iv_len = 40 if hashed else 8
    child_chunks = leaf_chunks
    while True:
        items = [(ch[0][0], b"\0" * iv_len) for ch in child_chunks]
        if _node_fits([k for k, _ in items], [iv_len] * len(items), True, fixed):
            levels.append([items])  # root chunk
            break
        chunks = pack(items)
        levels.append(chunks)
        child_chunks = chunks
    node_count = sum(len(lvl) for lvl in levels)
    # Longest key/value: apfsck tracks every record including internal ones.
    all_keys = [k for k, _ in entries]
    longest_val = max(len(v) for _, v in entries)
    if len(levels) > 1:
        longest_val = max(longest_val, iv_len)
        for lvl in levels[1:]:
            for ch in lvl:
                for k, _ in ch:
                    all_keys.append(k)
    return levels, dict(key_count=len(entries), node_count=node_count,
                        longest_key=max((len(k) for k in all_keys), default=0),
                        longest_val=longest_val)


def _node_fits(keys, vals_len, is_root, fixed):
    n = len(keys)
    if fixed:
        toc_size = ((BS - 0x38) // (fixed[0] + fixed[1] + 4)) * 4
        # internal nodes use a smaller value size and hence a larger table;
        # be conservative and use the leaf-sized table for capacity checks
        toc_size = max(toc_size, ((BS - 0x38) // (fixed[0] + 8 + 4)) * 4)
    else:
        toc_size = max(align8(n * 8), 8)
    total = 0x38 + toc_size + sum(len(k) for k in keys) + sum(vals_len)
    return total <= BS - (40 if is_root else 0)


def render_btree_node(entries, vals, *, fixed, is_root, level, subtype, flags,
                      physical, own_oid, headerless, hashed, key_size, val_size,
                      stats):
    buf = bytearray(BS)
    if not headerless:
        otype = OT_BTREE if is_root else OT_BTREE_NODE
        if physical:
            otype |= OBJ_PHYSICAL
        struct.pack_into("<QQII", buf, 8, own_oid, 1, otype, subtype)
    n = len(entries)
    keys = [k for k, _ in entries]
    toc_entry = 4 if fixed else 8
    if fixed:
        ksz, vsz_leaf = fixed
        vsz = vsz_leaf if level == 0 else (72 if hashed else 8)
        toc_len = ((BS - 0x38) // (ksz + vsz + 4)) * 4
        n = n  # records share the preallocated table
    else:
        toc_len = max(align8(n * toc_entry), 8)
    keys_start = 0x38 + toc_len
    vals_end = BS - (40 if is_root else 0)
    nflags = (BTNODE_ROOT if is_root else 0) | (BTNODE_LEAF if level == 0 else 0)
    if fixed:
        nflags |= BTNODE_FIXED_KV_SIZE
    if hashed:
        nflags |= BTNODE_HASHED | BTNODE_NOHEADER
    struct.pack_into("<HHI", buf, 0x20, nflags, level, n)
    struct.pack_into("<HH", buf, 0x28, 0, toc_len)
    key_off = 0
    key_pos = []
    for k in keys:
        key_pos.append(key_off)
        buf[keys_start + key_off:keys_start + key_off + len(k)] = k
        key_off += len(k)
    val_cursor = 0
    val_pos = []
    for v in vals:
        val_cursor += len(v)
        start = vals_end - val_cursor
        buf[start:start + len(v)] = v
        val_pos.append(val_cursor)
    for i in range(n):
        if fixed:
            struct.pack_into("<HH", buf, 0x38 + 4 * i, key_pos[i], val_pos[i])
        else:
            struct.pack_into("<HHHH", buf, 0x38 + 8 * i, key_pos[i], len(keys[i]),
                             val_pos[i], len(vals[i]))
    free_len = vals_end - (keys_start + key_off) - val_cursor
    assert free_len >= 0
    struct.pack_into("<HH", buf, 0x2C, key_off, free_len)
    struct.pack_into("<HH", buf, 0x30, 0xFFFF, 0)
    struct.pack_into("<HH", buf, 0x34, 0xFFFF, 0)
    if is_root:
        struct.pack_into("<IIIIIIQQ", buf, BS - 40, flags, BS, key_size, val_size,
                         stats["longest_key"], stats["longest_val"],
                         stats["key_count"], stats["node_count"])
    if not headerless:
        buf[0:8] = b"\0" * 8
        struct.pack_into("<Q", buf, 0, fletcher64(bytes(buf)))
    return bytes(buf)


def write_btree(c, entries, *, subtype, flags, physical, fixed=None,
                root_oid=None, headerless=False, hashed=False,
                key_size=0, val_size=0):
    """Write all nodes of a b-tree; entries must already be sorted.

    Returns (root_oid, root_paddr, [(oid, paddr), ...]).
    """
    levels, stats = plan_btree(entries, fixed, hashed)
    if len(levels) == 1 and not levels[0]:  # empty tree
        paddr = c.alloc(1)
        oid = paddr if physical else (root_oid if root_oid is not None else c.alloc_virt_oid())
        blk = render_btree_node([], [], fixed=fixed, is_root=True, level=0,
                                subtype=subtype, flags=flags, physical=physical,
                                own_oid=oid, headerless=headerless, hashed=hashed,
                                key_size=key_size, val_size=val_size, stats=stats)
        c.write_block(paddr, blk)
        return oid, paddr, [(oid, paddr)]

    iv_len = 40 if hashed else 8
    nodes = []
    # leaves
    current = []  # (first_key, oid, paddr, blk)
    single_leaf_root = len(levels) == 1
    if single_leaf_root:
        if root_oid is None and not physical:
            root_oid = c.alloc_virt_oid()
    for idx, chunk in enumerate(levels[0]):
        is_root = single_leaf_root
        paddr = c.alloc(1)
        if physical:
            oid = paddr
        elif is_root:
            oid = root_oid
        else:
            oid = c.alloc_virt_oid()
        blk = render_btree_node(chunk, [v for _, v in chunk], fixed=fixed,
                                is_root=is_root, level=0, subtype=subtype, flags=flags,
                                physical=physical, own_oid=oid, headerless=headerless,
                                hashed=hashed, key_size=key_size, val_size=val_size,
                                stats=stats)
        c.write_block(paddr, blk)
        nodes.append((oid, paddr))
        current.append((chunk[0][0], oid, paddr, blk))
    if single_leaf_root:
        return root_oid if not physical else current[0][1], current[0][2], nodes
    for lvl in range(1, len(levels)):
        is_root_level = lvl == len(levels) - 1
        chunks = levels[lvl]
        new_current = []
        # chunks correspond in order to current children
        child_idx = 0
        for chunk in chunks:
            is_root = is_root_level and len(chunks) == 1
            # chunk keys are first keys of children; build values from children
            vals = []
            for k, _ in chunk:
                fk, coid, cpaddr, cblk = current[child_idx]
                assert fk == k
                if hashed:
                    vals.append(p64((coid - root_oid) & 0xFFFFFFFFFFFFFFFF) + hashlib.sha256(cblk).digest())
                else:
                    vals.append(p64(coid))
                child_idx += 1
            # sanity: all children consumed
            paddr = c.alloc(1)
            if physical:
                oid = paddr
            elif is_root:
                oid = root_oid
            else:
                oid = c.alloc_virt_oid()
            blk = render_btree_node(chunk, vals, fixed=fixed, is_root=is_root,
                                    level=lvl, subtype=subtype, flags=flags,
                                    physical=physical, own_oid=oid, headerless=headerless,
                                    hashed=hashed, key_size=key_size, val_size=val_size,
                                    stats=stats)
            c.write_block(paddr, blk)
            nodes.append((oid, paddr))
            new_current.append((chunk[0][0], oid, paddr, blk))
        assert child_idx == len(current), (child_idx, len(current))
        current = new_current
    assert len(current) == 1
    return current[0][1], current[0][2], nodes


# --------------------------------------------------------------------------
# Container
# --------------------------------------------------------------------------

class Container:
    def __init__(self, block_count=16384, uuid=None):
        self.block_count = block_count
        self.blocks = {}
        self.used = set()
        self.xid = 1
        self.uuid = uuid or bytes(range(0x10, 0x20))
        self.volumes = []
        self.next_oid = 1024 + 8192
        self._virt_oid = 1024 + 2000
        self._fs_oid = 1026
        self.next_xattr_id = 5000
        self._setup_layout()

    def alloc_virt_oid(self):
        oid = self._virt_oid
        self._virt_oid += 1
        return oid

    def alloc_fs_oid(self):
        oid = self._fs_oid
        self._fs_oid += 1
        return oid

    def _setup_layout(self):
        bc = self.block_count
        self.bpc = 8 * BS
        self.chunk_count = (bc + self.bpc - 1) // self.bpc
        self.chunks_per_cib = (BS - 40) // 32
        self.cib_count = (self.chunk_count + self.chunks_per_cib - 1) // self.chunks_per_cib
        assert self.cib_count == 1, "test builder only supports one chunk-info block"
        self.desc_blocks = cpoint_desc_blocks(bc)
        self.data_blocks = cpoint_data_blocks(bc)
        self.desc_base = 1
        self.data_base = 1 + self.desc_blocks
        self.cpoint_end = self.data_base + self.data_blocks
        self.main_omap_bno = self.cpoint_end
        self.main_omap_root_bno = self.cpoint_end + 1
        self.ip_bmap_base = self.cpoint_end + 10
        self.ip_blocks = (self.chunk_count + self.cib_count) * 3
        self.ip_bm_size = 1
        self.ip_bmap_blocks = 16
        self.first_chunk_bmap = self.ip_bmap_base + self.ip_bmap_blocks
        self.ip_base = self.first_chunk_bmap
        self.used_chunks_end = (self.ip_base + self.ip_blocks + self.bpc - 1) // self.bpc
        assert self.used_chunks_end == 1
        self.cib_bno = self.first_chunk_bmap + self.used_chunks_end
        self.first_cib = self.cib_bno
        self.alloc_ptr = self.ip_base + self.ip_blocks
        self.used.update(range(0, self.data_base + self.data_blocks))
        self.used.update([self.main_omap_bno, self.main_omap_root_bno])
        self.used.update(range(self.ip_bmap_base, self.ip_bmap_base + self.ip_bmap_blocks))
        self.used.update(range(self.ip_base, self.ip_base + self.ip_blocks))
        self.ip_used = {0, self.cib_bno - self.ip_base}
        self.bm_addr_off = 0x150 + 8 * self.ip_bm_size
        self.bm_free_next_off = self.bm_addr_off + align8(2 * self.ip_bm_size)
        self.cib_addr_base_off = self.bm_free_next_off + 2 * self.ip_bmap_blocks
        self.tier2_addr_off = self.cib_addr_base_off + 8 * self.cib_count

    def alloc(self, n=1):
        p = self.alloc_ptr
        while True:
            ok = True
            for i in range(n):
                if p + i >= self.block_count or (p + i) in self.used:
                    ok = False
                    p += 1
                    break
            if ok:
                break
        for i in range(n):
            self.used.add(p + i)
        self.alloc_ptr = p + n
        return p

    def write_block(self, bno, data):
        assert len(data) == BS, (bno, len(data))
        self.blocks[bno] = bytes(data)

    def read_block(self, bno):
        return self.blocks.get(bno, b"\0" * BS)

    def save(self, path):
        self.finalize()
        tmp = path + ".tmp"
        with open(tmp, "wb") as f:
            f.truncate(self.block_count * BS)
            for bno in sorted(self.blocks):
                data = self.blocks[bno]
                if any(data):
                    f.seek(bno * BS)
                    f.write(data)
        os.replace(tmp, path)

    # ------------------------------------------------------------- skeleton

    def _empty_btree_root_block(self, oid, header_type, subtype, footer_flags,
                                key_size, val_size, is_fixed):
        if is_fixed:
            table_len = ((BS - 0x38) // (key_size + val_size + 4)) * 4
        else:
            table_len = 128
        buf = bytearray(BS)
        flags = BTNODE_ROOT | BTNODE_LEAF | (BTNODE_FIXED_KV_SIZE if is_fixed else 0)
        struct.pack_into("<HHI", buf, 0x20, flags, 0, 0)
        struct.pack_into("<HH", buf, 0x28, 0, table_len)
        free_len = BS - 0x38 - table_len - 40
        struct.pack_into("<HH", buf, 0x2C, 0, free_len)
        struct.pack_into("<HH", buf, 0x30, 0xFFFF, 0)
        struct.pack_into("<HH", buf, 0x34, 0xFFFF, 0)
        struct.pack_into("<IIIIIIQQ", buf, BS - 40, footer_flags, BS, key_size,
                         val_size, key_size, val_size, 0, 1)
        set_header(buf, oid, header_type, subtype)
        return bytes(buf)

    def _write_ephemeral_objects(self):
        db = self.data_base
        buf = bytearray(BS)
        struct.pack_into("<QQQQIIIIQQQII", buf, 0x20,
                         1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, BS - 0x70)
        set_header(buf, 1025, OBJ_EPHEMERAL | OT_REAPER, 0)
        self.write_block(db + 0, bytes(buf))
        b_ip = self._empty_btree_root_block(
            1028, OBJ_EPHEMERAL | OT_BTREE, OT_SPACEMAN_FREE_QUEUE,
            BTREE_ALLOW_GHOSTS | BTREE_EPHEMERAL, 16, 8, True)
        self.write_block(db + 2, b_ip)
        b_main = self._empty_btree_root_block(
            1029, OBJ_EPHEMERAL | OT_BTREE, OT_SPACEMAN_FREE_QUEUE,
            BTREE_ALLOW_GHOSTS | BTREE_EPHEMERAL, 16, 8, True)
        self.write_block(db + 3, b_main)
        buf = bytearray(BS)
        struct.pack_into("<II", buf, 0x20, 1, 4)
        maps = [
            (OBJ_EPHEMERAL | OT_REAPER, 0, BS, 1025, db + 0),
            (OBJ_EPHEMERAL | OT_SPACEMAN, 0, BS, 1024, db + 1),
            (OBJ_EPHEMERAL | OT_BTREE, OT_SPACEMAN_FREE_QUEUE, BS, 1028, db + 2),
            (OBJ_EPHEMERAL | OT_BTREE, OT_SPACEMAN_FREE_QUEUE, BS, 1029, db + 3),
        ]
        off = 0x28
        for mt, mst, msz, moid, mpaddr in maps:
            struct.pack_into("<IIIIQQQ", buf, off, mt, mst, msz, 0, 0, moid, mpaddr)
            off += 40
        set_header(buf, self.desc_base, OBJ_PHYSICAL | OT_CHECKPOINT_MAP, 0)
        self.write_block(self.desc_base, bytes(buf))

    def _write_spaceman(self):
        bc = self.block_count
        buf = bytearray(BS)
        struct.pack_into("<IIII", buf, 0x20, BS, self.bpc, self.chunks_per_cib, 507)
        free_total = bc - len(self.used)
        struct.pack_into("<QQIIQIIQ", buf, 0x30, bc, self.chunk_count, self.cib_count, 0,
                         free_total, self.cib_addr_base_off, 0, 0)
        struct.pack_into("<QQIIQIIQ", buf, 0x60, 0, 0, 0, 0, 0, self.tier2_addr_off, 0, 0)
        struct.pack_into("<II", buf, 0x90, 0, 16)
        struct.pack_into("<QII", buf, 0x98, self.ip_blocks, self.ip_bm_size, self.ip_bmap_blocks)
        struct.pack_into("<QQ", buf, 0xA8, self.ip_bmap_base, self.ip_base)
        for i, (tree_oid, limit) in enumerate([(1028, ip_fq_node_limit(self.chunk_count)),
                                               (1029, main_fq_node_limit(bc))]):
            struct.pack_into("<QQQHH", buf, 0xC8 + 40 * i, 0, tree_oid, 0, limit, 0)
        struct.pack_into("<HH", buf, 0x140, self.ip_bm_size, self.ip_bmap_blocks - 1)
        struct.pack_into("<IIII", buf, 0x144, 0x150, self.bm_addr_off,
                         self.bm_free_next_off, 1)
        struct.pack_into("<H", buf, self.bm_addr_off, 0)
        for i in range(1, self.ip_bmap_blocks):
            struct.pack_into("<H", buf, self.bm_addr_off + 2 * i, 0xFFFF)
        for i in range(self.ip_bm_size):
            struct.pack_into("<H", buf, self.bm_free_next_off + 2 * i, 0xFFFF)
        for i in range(self.ip_bm_size, self.ip_bmap_blocks - 1):
            struct.pack_into("<H", buf, self.bm_free_next_off + 2 * i, i + 1)
        struct.pack_into("<H", buf, self.bm_free_next_off + 2 * (self.ip_bmap_blocks - 1), 0xFFFF)
        struct.pack_into("<Q", buf, 0x150, self.xid)
        struct.pack_into("<Q", buf, self.cib_addr_base_off, self.first_cib)
        set_header(buf, 1024, OBJ_EPHEMERAL | OT_SPACEMAN, 0)
        self.write_block(self.data_base + 1, bytes(buf))

    def _write_ip_bitmap(self):
        buf = bytearray(BS)
        for b in self.ip_used:
            buf[b // 8] |= 1 << (b % 8)
        self.write_block(self.ip_bmap_base, bytes(buf))

    def _write_chunk_bitmap_and_cib(self):
        bmap = bytearray(BS)
        for b in self.used:
            if b < self.bpc:
                bmap[b // 8] |= 1 << (b % 8)
        self.write_block(self.first_chunk_bmap, bytes(bmap))
        cib = bytearray(BS)
        struct.pack_into("<II", cib, 0x20, 0, self.chunk_count)
        off = 0x28
        for c in range(self.chunk_count):
            start = c * self.bpc
            count = min(self.bpc, self.block_count - start)
            if c < self.used_chunks_end:
                baddr = self.first_chunk_bmap + c
                used_here = sum(1 for b in self.used if start <= b < start + count)
                free = count - used_here
            else:
                baddr = 0
                free = count
            struct.pack_into("<QQIIQ", cib, off, self.xid, start, count, free, baddr)
            off += 32
        set_header(cib, self.cib_bno, OBJ_PHYSICAL | OT_SPACEMAN_CIB, 0)
        self.write_block(self.cib_bno, bytes(cib))

    def finalize(self):
        self._write_ephemeral_objects()
        self._write_spaceman()
        # container object map
        omap = bytearray(BS)
        struct.pack_into("<II", omap, 0x20, 1, 0)
        struct.pack_into("<II", omap, 0x28, OBJ_PHYSICAL | OT_BTREE, OBJ_PHYSICAL | OT_BTREE)
        struct.pack_into("<Q", omap, 0x30, self.main_omap_root_bno)
        set_header(omap, self.main_omap_bno, OBJ_PHYSICAL | OT_OMAP, 0)
        self.write_block(self.main_omap_bno, bytes(omap))
        entries = []
        for fs_oid, vsb_paddr, _vol in self.volumes:
            entries.append((p64(fs_oid) + p64(self.xid), p32(0) + p32(BS) + p64(vsb_paddr)))
        entries.sort(key=lambda kv: struct.unpack_from("<QQ", kv[0], 0))
        levels, stats = plan_btree(entries, (16, 16), False)
        assert len(levels) == 1 and len(levels[0]) <= 1, "container omap must fit one node"
        blk = render_btree_node(entries, [v for _, v in entries], fixed=(16, 16),
                                is_root=True, level=0, subtype=OT_OMAP, flags=BTREE_PHYSICAL,
                                physical=True, own_oid=self.main_omap_root_bno,
                                headerless=False, hashed=False, key_size=16, val_size=16,
                                stats=stats)
        self.write_block(self.main_omap_root_bno, blk)

        sb = bytearray(BS)
        struct.pack_into("<IIQ", sb, 0x20, NX_MAGIC, BS, self.block_count)
        struct.pack_into("<QQQ", sb, 0x30, 0, 0, 2)
        sb[0x48:0x58] = self.uuid
        struct.pack_into("<QQ", sb, 0x58, self.next_oid, self.xid + 1)
        struct.pack_into("<II", sb, 0x68, self.desc_blocks, self.data_blocks)
        struct.pack_into("<QQ", sb, 0x70, self.desc_base, self.data_base)
        struct.pack_into("<IIII", sb, 0x80, 2, 4, 0, 2)
        struct.pack_into("<II", sb, 0x90, 0, 4)
        struct.pack_into("<QQQ", sb, 0x98, 1024, self.main_omap_bno, 1025)
        size = self.block_count * BS
        max_vols = min(100, (size + 512 * 1024 * 1024 - 1) // (512 * 1024 * 1024))
        struct.pack_into("<II", sb, 0xB0, 0, max_vols)
        for i, (fs_oid, _p, _v) in enumerate(self.volumes):
            assert i < max_vols, "too many volumes for this container size"
            struct.pack_into("<Q", sb, 0xB8 + 8 * i, fs_oid)
        min_block_count = main_fq_node_limit(self.block_count) if size < 128 * 1024 * 1024 else 8
        struct.pack_into("<Q", sb, 0x520, (min_block_count << 32) | (4 << 16) | 1)
        set_header(sb, 1, OBJ_EPHEMERAL | OT_NX, 0)
        self.write_block(0, bytes(sb))
        self.write_block(self.desc_base + 1, bytes(sb))
        self._write_ip_bitmap()
        self._write_chunk_bitmap_and_cib()


# --------------------------------------------------------------------------
# Volume builder
# --------------------------------------------------------------------------

class Volume:
    def __init__(self, name, incompat=0, features=APFS_FEATURE_HARDLINK_MAP_RECORDS,
                 role=0, flags=APFS_FS_UNENCRYPTED, uuid=None, sealed=False,
                 skip_trees=False):
        self.name = name
        self.incompat = incompat
        self.features = features
        self.role = role
        self.flags = flags
        self.uuid = uuid or bytes(reversed(range(0x30, 0x40)))
        self.sealed = sealed
        self.skip_trees = skip_trees
        self.case_insensitive = bool(incompat & APFS_INCOMPAT_CASE_INSENSITIVE)
        self.hashed_drec = bool(incompat & (APFS_INCOMPAT_CASE_INSENSITIVE |
                                            APFS_INCOMPAT_NORMALIZATION_INSENSITIVE))
        self.nodes = {}
        self.dir_children = {1: []}
        self._add_dir_node(2, 1, "root", 0o755)
        self._add_dir_node(3, 1, "private-dir", 0o700)
        self.dir_children[1].append(("root", 2, DT_DIR))
        self.dir_children[1].append(("private-dir", 3, DT_DIR))

    def _add_dir_node(self, ino, parent, name, mode):
        self.nodes[ino] = dict(kind="dir", parent=parent, name=name,
                               mode=MODE_DIR | mode, mtime=1700000000_000000000,
                               uid=0, gid=0, xattrs=[])
        self.dir_children.setdefault(ino, [])

    def add_dir(self, parent, name, ino, mode=0o755, mtime=1700000000_000000000):
        self._add_dir_node(ino, parent, name, mode)
        self.nodes[ino]["mtime"] = mtime
        self.dir_children.setdefault(parent, []).append((name, ino, DT_DIR))

    def add_file(self, parent, name, ino, data=b"", chunks=None, xattrs=(),
                 mode=0o644, mtime=1700000000_000000000, uid=1000, gid=1000,
                 reverse_alloc=False, compressed=None):
        if chunks is None:
            chunks = [("data", data)] if (data or compressed is None) else []
        self.nodes[ino] = dict(kind="file", parent=parent, name=name,
                               mode=MODE_REG | mode, mtime=mtime, uid=uid, gid=gid,
                               chunks=chunks, xattrs=list(xattrs),
                               reverse_alloc=reverse_alloc, compressed=compressed)
        self.dir_children.setdefault(parent, []).append((name, ino, DT_REG))

    def add_symlink(self, parent, name, ino, target, mtime=1700000000_000000000):
        self.nodes[ino] = dict(kind="symlink", parent=parent, name=name,
                               mode=MODE_LNK | 0o755, mtime=mtime, uid=0, gid=0,
                               target=target, xattrs=[])
        self.dir_children.setdefault(parent, []).append((name, ino, DT_LNK))

    def build(self, c):
        catalog = []  # (sort tuple, key, val)
        extentrefs = []  # (paddr, blocks, owner_oid)
        file_extent_recs = []  # (oid, logical, len, paddr)
        counts = dict(files=0, dirs=0, symlinks=0, other=0)
        nchildren = {k: len(v) for k, v in self.dir_children.items()}

        def add_inode_record(ino, node, nchild, nlink, internal, bsd, uncomp, xfields):
            key = make_key_hdr(ino, T_INODE)
            val = make_inode_val(node["parent"], ino, node["mode"], node["mtime"],
                                 uid=node["uid"], gid=node["gid"], nchildren=nchild,
                                 nlink=nlink, internal_flags=internal, bsd_flags=bsd,
                                 uncompressed_size=uncomp, xfields=xfields)
            catalog.append(((ino, T_INODE, 0, b""), key, val))

        def alloc_and_write(owner, data):
            blocks = (len(data) + BS - 1) // BS
            paddr = c.alloc(blocks)
            padded = data + b"\0" * (blocks * BS - len(data))
            for i in range(blocks):
                chunk = padded[i * BS:(i + 1) * BS]
                if any(chunk):
                    c.write_block(paddr + i, chunk)
            extentrefs.append((paddr, blocks, owner))
            return blocks * BS, [(paddr, blocks)]

        def add_xattrs(ino, xattrs):
            for name, value, mode in xattrs:
                key = make_xattr_key(ino, name)
                if mode == "embed":
                    val = make_xattr_val_embedded(value, fs_owned=(name == SYMLINK_EA))
                elif mode == "claim":
                    # stream record that claims `value` bytes without any
                    # backing extents (malformed image guard tests)
                    xobj = c.next_xattr_id
                    c.next_xattr_id += 1
                    val = make_xattr_val_stream(xobj, value, value)
                else:
                    xobj = c.next_xattr_id
                    c.next_xattr_id += 1
                    alloced, ext = alloc_and_write(xobj, value)
                    logical = 0
                    for paddr, blocks in ext:
                        file_extent_recs.append((xobj, logical, blocks * BS, paddr))
                        logical += blocks * BS
                    val = make_xattr_val_stream(xobj, len(value), alloced)
                catalog.append(((ino, T_XATTR, 0, name.encode()), key, val))

        # inode records
        for ino in sorted(self.nodes):
            node = self.nodes[ino]
            kind = node["kind"]
            xattrs = list(node.get("xattrs", []))
            xfields = [(X_NAME, XF_DO_NOT_COPY, node["name"].encode() + b"\0")]
            if kind == "dir":
                if ino >= 16:
                    counts["dirs"] += 1
                add_inode_record(ino, node, nchildren.get(ino, 0), 1,
                                 INO_NO_RSRC_FORK, 0, 0, xfields)
            elif kind == "symlink":
                counts["symlinks"] += 1
                xattrs.append((SYMLINK_EA, node["target"].encode(), "embed"))
                add_xattrs(ino, xattrs)
                add_inode_record(ino, node, 0, 1, INO_NO_RSRC_FORK, 0, 0, xfields)
            else:
                counts["files"] += 1
                comp = node["compressed"]
                if comp is not None:
                    internal = INO_HAS_RSRC_FORK if comp.get("rsrc") is not None else INO_NO_RSRC_FORK
                    bsd = 0x20
                    uncomp = 0
                    if comp.get("rsrc") is not None:
                        xattrs.append((RSRC_EA, comp["rsrc"], "stream"))
                    if comp.get("has_uncompressed"):
                        internal |= INO_HAS_UNCOMPRESSED_SIZE
                        uncomp = comp["uncompressed_size"]
                    xattrs.append((DECMPFS_EA, comp["xattr"], "embed"))
                    add_xattrs(ino, xattrs)
                    add_inode_record(ino, node, 0, 1, internal, bsd, uncomp, xfields)
                    continue
                chunks = node["chunks"]
                data_idxs = [i for i, ch in enumerate(chunks) if ch[0] == "data"]
                order = list(reversed(data_idxs)) if node["reverse_alloc"] else data_idxs
                phys = {}
                for idx in order:
                    data = chunks[idx][1]
                    if data:
                        _, ext = alloc_and_write(ino, data)
                        phys[idx] = ext[0]
                logical = 0
                alloced = 0
                logical_size = 0
                sparse_bytes = 0
                for idx, ch in enumerate(chunks):
                    if ch[0] == "data":
                        if not ch[1]:
                            continue
                        paddr, blocks = phys[idx]
                        ln = blocks * BS
                        file_extent_recs.append((ino, logical, ln, paddr))
                        logical += ln
                        alloced += ln
                        logical_size += len(ch[1])
                    elif ch[0] == "hole":
                        ln = ch[1] * BS
                        file_extent_recs.append((ino, logical, ln, 0))
                        logical += ln
                        alloced += ln
                        logical_size += ln
                        sparse_bytes += ln
                    else:
                        raise ValueError(ch)
                internal = INO_NO_RSRC_FORK
                if sparse_bytes:
                    internal |= INO_IS_SPARSE
                    xfields.append((X_SPARSE_BYTES,
                                    XF_SYSTEM_FIELD | XF_CHILDREN_INHERIT, p64(sparse_bytes)))
                xfields.append((X_DSTREAM, XF_SYSTEM_FIELD,
                                make_dstream_val(logical_size, alloced)))
                add_xattrs(ino, xattrs)
                add_inode_record(ino, node, 0, 1, internal, 0, 0, xfields)
                if logical_size or alloced or chunks:
                    # dstream-id record: a regular (non-xattr) data stream
                    catalog.append(((ino, T_DSTREAM_ID, 0, b""),
                                    make_key_hdr(ino, T_DSTREAM_ID), p32(1)))

        # dentry records: object id is the containing directory (2 for root
        # children), except the root/private entries stored under parent 1
        for parent, kids in self.dir_children.items():
            for name, ino, dtype in kids:
                pkey = 1 if ino in (2, 3) else parent
                key = make_drec_key(pkey, name, self.hashed_drec, self.case_insensitive)
                if self.hashed_drec:
                    sortk = (pkey, T_DIR_REC, dentry_hash(name, self.case_insensitive),
                             name.encode())
                else:
                    sortk = (pkey, T_DIR_REC, 0, name.encode())
                val = make_drec_val(ino, dtype, self.nodes[ino]["mtime"])
                catalog.append((sortk, key, val))

        for oid, logical, ln, paddr in file_extent_recs:
            key = make_key_hdr(oid, T_FILE_EXTENT) + p64(logical)
            val = p64(ln) + p64(paddr) + p64(0)
            if not self.sealed:
                catalog.append(((oid, T_FILE_EXTENT, logical, b""), key, val))

        catalog.sort(key=lambda r: r[0])

        # extent reference tree (physical)
        ext_entries = []
        for paddr, blocks, owner in extentrefs:
            key = make_key_hdr(paddr, T_EXTENT)
            val = p64((1 << 60) | blocks) + p64(owner) + p32(1)
            ext_entries.append(((paddr, T_EXTENT), key, val))
        ext_entries.sort(key=lambda x: x[0])
        ext_oid, ext_paddr, ext_nodes = write_btree(
            c, [(k, v) for _, k, v in ext_entries], subtype=OT_BLOCKREFTREE,
            flags=BTREE_PHYSICAL | BTREE_KV_NONALIGNED, physical=True,
            key_size=0, val_size=0)

        # snapshot metadata tree (empty physical, variable KV)
        snap_oid, snap_paddr, snap_nodes = write_btree(
            c, [], subtype=OT_SNAPMETATREE,
            flags=BTREE_PHYSICAL | BTREE_KV_NONALIGNED, physical=True,
            key_size=0, val_size=0)

        # catalog tree (virtual, variable KV; hashed/headerless if sealed)
        if self.sealed:
            cat_flags = BTREE_KV_NONALIGNED | BTREE_HASHED | BTREE_NOHEADER
        else:
            cat_flags = BTREE_KV_NONALIGNED
        cat_entries = [(k, v) for _, k, v in catalog]
        root_oid = c.alloc_virt_oid()
        cat_root_oid, cat_root_paddr, cat_nodes = write_btree(
            c, cat_entries, subtype=OT_FSTREE, flags=cat_flags, physical=False,
            root_oid=root_oid, headerless=self.sealed, hashed=self.sealed,
            key_size=0, val_size=0)

        # file extent tree for sealed volumes (physical, fixed KV)
        fext_oid = 0
        fext_paddr = 0
        fext_nodes = []
        if self.sealed:
            fext_entries = []
            for oid, logical, ln, paddr in file_extent_recs:
                key = p64(oid) + p64(logical)
                val = p64(ln) + p64(paddr)
                fext_entries.append(((oid, logical), key, val))
            fext_entries.sort(key=lambda x: x[0])
            fext_oid, fext_paddr, fext_nodes = write_btree(
                c, [(k, v) for _, k, v in fext_entries], subtype=OT_FEXT_TREE,
                flags=BTREE_PHYSICAL, physical=True, fixed=(16, 16),
                key_size=16, val_size=16)

        # integrity metadata for sealed volumes (virtual object, mapped by omap)
        integrity_oid = 0
        integrity_paddr = 0
        if self.sealed:
            integrity_oid = c.alloc_virt_oid()
            integrity_paddr = c.alloc(1)
            meta = bytearray(BS)
            struct.pack_into("<IIIIQ", meta, 0x20, 2, 0, 1, 0x80, 0)
            meta[0x80:0xA0] = hashlib.sha256(c.read_block(cat_root_paddr)).digest()
            set_header(meta, integrity_oid, OT_INTEGRITY_META, 0)
            c.write_block(integrity_paddr, bytes(meta))

        # volume object map (sealed catalog nodes are stored without headers)
        cat_omap_flags = 8 if self.sealed else 0
        omap_entries = [(p64(oid) + p64(1), p32(cat_omap_flags) + p32(BS) + p64(paddr))
                        for oid, paddr in cat_nodes]
        if self.sealed:
            omap_entries.append((p64(integrity_oid) + p64(1),
                                 p32(0) + p32(BS) + p64(integrity_paddr)))
        omap_entries.sort(key=lambda kv: struct.unpack_from("<QQ", kv[0], 0))
        omap_root_oid, omap_root_paddr, omap_nodes = write_btree(
            c, omap_entries, subtype=OT_OMAP, flags=BTREE_PHYSICAL, physical=True,
            fixed=(16, 16), key_size=16, val_size=16)
        omap_paddr = c.alloc(1)
        omap = bytearray(BS)
        struct.pack_into("<II", omap, 0x20, 0, 0)
        struct.pack_into("<II", omap, 0x28, OBJ_PHYSICAL | OT_BTREE, OBJ_PHYSICAL | OT_BTREE)
        struct.pack_into("<Q", omap, 0x30, omap_root_paddr)
        set_header(omap, omap_paddr, OBJ_PHYSICAL | OT_OMAP, 0)
        c.write_block(omap_paddr, bytes(omap))

        # volume superblock
        vsb_paddr = c.alloc(1)
        fs_oid = c.alloc_fs_oid()
        fs_index = len(c.volumes)
        vsb = bytearray(BS)
        struct.pack_into("<II", vsb, 0x20, APFS_MAGIC, fs_index)
        struct.pack_into("<QQQ", vsb, 0x28, self.features, 0, self.incompat)
        alloc_count = 0
        if self.skip_trees:
            # volume with deliberately unreadable metadata (e.g. encrypted);
            # apfsck is not expected to accept these images
            alloc_count = 5
            struct.pack_into("<QQQ", vsb, 0x80, 0, 0, 0)
        else:
            alloc_count = (len(cat_nodes) + len(ext_nodes) + len(snap_nodes) +
                           len(omap_nodes) + (len(fext_nodes) if self.sealed else 0) +
                           (1 if self.sealed else 0) + 1)
            # +1 above is the volume omap object itself
            data_blocks = sum(blocks for _p, blocks, _o in extentrefs)
            alloc_count += data_blocks
            struct.pack_into("<QQQ", vsb, 0x80, omap_paddr, cat_root_oid,
                             ext_paddr if not self.sealed else ext_oid)
        struct.pack_into("<IIII", vsb, 0x74, OBJ_VIRTUAL | OT_BTREE,
                         OBJ_PHYSICAL | OT_BTREE, OBJ_PHYSICAL | OT_BTREE, 0)
        struct.pack_into("<Q", vsb, 0x58, alloc_count)
        # next_obj_id must exceed every inode number in use; system-volume
        # inodes in a volume group have bit 59 set, so a fixed 10000 is too small.
        next_obj_id = max(10000, (max(self.nodes) if self.nodes else 0) + 16)
        struct.pack_into("<Q", vsb, 0xB0, next_obj_id)
        struct.pack_into("<QQQQQ", vsb, 0xB8, counts["files"], counts["dirs"],
                         counts["symlinks"], counts["other"], 0)
        vsb[0xF0:0x100] = self.uuid
        struct.pack_into("<Q", vsb, 0x100, 1700000000)
        struct.pack_into("<Q", vsb, 0x108, self.flags)
        vsb[0x110:0x118] = b"mk_apfs\0"
        struct.pack_into("<Q", vsb, 0x120, 1700000000)
        struct.pack_into("<Q", vsb, 0x128, 1)
        name_raw = self.name.encode("utf-8")
        assert b"/" not in name_raw and len(name_raw) < 256
        vsb[0x2C0:0x2C0 + len(name_raw)] = name_raw
        struct.pack_into("<I", vsb, 0x3C0, 3)
        struct.pack_into("<H", vsb, 0x3C4, self.role)
        # fix: 0x80 block overwritten order below
        if not self.skip_trees:
            struct.pack_into("<QQQQ", vsb, 0x80, omap_paddr, cat_root_oid,
                             ext_paddr if not self.sealed else ext_oid, snap_oid)
            if self.sealed:
                struct.pack_into("<QQ", vsb, 0x400, integrity_oid, fext_paddr)
                struct.pack_into("<I", vsb, 0x410, OBJ_PHYSICAL | OT_BTREE)
        set_header(vsb, fs_oid, OBJ_VIRTUAL | OT_FS, 0)
        c.write_block(vsb_paddr, bytes(vsb))
        c.volumes.append((fs_oid, vsb_paddr, self))
        return fs_oid, vsb_paddr


# --------------------------------------------------------------------------
# Compression helpers
# --------------------------------------------------------------------------

def decmpfs_attr(algo, uncompressed_size, payload=b""):
    return struct.pack("<IIQ", 0x636D7066, algo, uncompressed_size) + payload


def build_zlib_rsrc(data):
    chunks = [data[i:i + 65536] for i in range(0, len(data), 65536)] or [b""]
    enc = []
    for ch in chunks:
        c = zlib.compress(ch)
        enc.append(c if len(c) < len(ch) else b"\xff" + ch)
    payload = bytearray()
    payload += p32(0) + p32(len(enc))
    # offsets in apfsck/apfs-fuse are relative to (data_offs + 4)
    off = 4 + 8 * len(enc)
    offs = []
    for e in enc:
        offs.append(off)
        off += len(e)
    for o, e in zip(offs, enc):
        payload += p32(o) + p32(len(e))
    for e in enc:
        payload += e
    hdr = struct.pack(">IIII", 0x100, 0, len(payload), 0)
    return hdr + b"\0" * (0x100 - 16) + bytes(payload)


def build_abs_rsrc(algo, data, compress):
    """Types 8/10/12/14 layout: absolute u32 offsets then chunks."""
    chunks = [data[i:i + 65536] for i in range(0, len(data), 65536)] or [b""]
    enc = []
    for ch in chunks:
        if algo in (10,):
            enc.append(b"\xcc" + ch)
        else:
            c = compress(ch)
            enc.append(c if len(c) < len(ch) else b"\xff" + ch)
    offsets = []
    pos = 4 * (len(enc) + 1)
    for e in enc:
        offsets.append(pos)
        pos += len(e)
    offsets.append(pos)
    return b"".join(p32(o) for o in offsets) + b"".join(enc)


def _zbm_stream(data):
    """LZBITMAP stream using only uncompressed chunks (valid for decoders)."""
    out = bytearray(b"ZBM\x09")
    for i in range(0, len(data), 0x8000):
        ch = data[i:i + 0x8000]
        ln = 6 + len(ch)
        out += bytes((ln & 0xFF, (ln >> 8) & 0xFF, (ln >> 16) & 0xFF,
                      len(ch) & 0xFF, (len(ch) >> 8) & 0xFF, (len(ch) >> 16) & 0xFF))
        out += ch
    out += b"\x06\x00\x00\x00\x00\x00"
    return bytes(out)


def build_zbm_attr(data):
    return decmpfs_attr(13, len(data), _zbm_stream(data))


def build_zbm_rsrc(data):
    chunks = [data[i:i + 65536] for i in range(0, len(data), 65536)] or [b""]
    enc = [_zbm_stream(ch) for ch in chunks]
    offsets = []
    pos = 4 * (len(enc) + 1)
    for e in enc:
        offsets.append(pos)
        pos += len(e)
    offsets.append(pos)
    return b"".join(p32(o) for o in offsets) + b"".join(enc)


def build_plain_attr(data):
    return decmpfs_attr(9, len(data), b"\xcc" + data)


def build_zlib_attr(data):
    return decmpfs_attr(3, len(data), zlib.compress(data))


# --------------------------------------------------------------------------
# Image definitions
# --------------------------------------------------------------------------

def build_basic(path):
    c = Container(16384, uuid=bytes(range(0x10, 0x20)))
    v = Volume("Data", incompat=APFS_INCOMPAT_CASE_INSENSITIVE,
               features=APFS_FEATURE_HARDLINK_MAP_RECORDS)
    t = 1700000000_000000000
    v.add_dir(2, "docs", 16, mtime=t + 5 * 10**9)
    v.add_dir(2, "empty", 17)
    v.add_dir(2, "中文目录", 18)
    v.add_file(2, "hello.txt", 19, b"hello apfs\n")
    v.add_file(16, "empty.bin", 20, b"")
    v.add_file(16, "readme.txt", 21, b"readme in docs\n")
    # each non-final chunk is block aligned (4096 bytes); extents are
    # written to disk in reverse order so the logical mapping is non-trivial
    v.add_file(2, "multi.bin", 22, b"", reverse_alloc=True,
               chunks=[("data", b"A" * 4096), ("data", b"B" * 3404)])
    v.add_file(2, "sparse.bin", 23, b"",
               chunks=[("data", bytes(range(256)) * 16),
                       ("hole", 2),
                       ("data", b"TAIL" * 1024)])
    v.add_symlink(2, "link-rel", 24, "hello.txt")
    v.add_symlink(16, "link-docs", 25, "readme.txt")
    v.add_symlink(2, "link-abs", 26, "/docs/readme.txt")
    v.add_symlink(2, "link-dir", 27, "docs")
    v.add_file(2, "attrs.txt", 28, b"has xattrs\n",
               xattrs=[("user.comment", b"hello xattr", "embed"),
                       ("user.empty", b"", "embed"),
                       ("user.large", bytes((i * 37) & 0xFF for i in range(9000)), "stream")])
    v.add_dir(2, "many", 29)
    for i in range(70):
        v.add_file(29, "f%03d.txt" % i, 30 + i, ("file number %d\n" % i).encode())
    comp = b"The quick brown fox jumps over the lazy dog. " * 200
    v.add_file(2, "comp_zlib.txt", 120, b"", compressed=dict(
        algo=3, xattr=build_zlib_attr(comp), has_uncompressed=False))
    big = (b"0123456789abcdef" * 4096) * 3 + b"tail-end"
    v.add_file(2, "comp_zlib_rsrc.bin", 121, b"", compressed=dict(
        algo=4, xattr=decmpfs_attr(4, len(big)), rsrc=build_zlib_rsrc(big),
        has_uncompressed=True, uncompressed_size=len(big)))
    plain = b"plain compressed payload " * 40
    v.add_file(2, "comp_plain.txt", 122, b"", compressed=dict(
        algo=9, xattr=build_plain_attr(plain), has_uncompressed=False))
    v.add_file(18, "文件.txt", 123, "中文内容\n".encode())
    lzbm = b"LZBITMAP uncompressed-chunk payload! " * 9
    v.add_file(2, "comp_zbm_rsrc.bin", 124, b"", compressed=dict(
        algo=14, xattr=decmpfs_attr(14, len(lzbm)),
        rsrc=build_zbm_rsrc(lzbm), has_uncompressed=True,
        uncompressed_size=len(lzbm)))
    v.build(c)
    c.save(path)


def build_sealed(path):
    c = Container(16384, uuid=bytes(range(0x20, 0x30)))
    v = Volume("System", incompat=APFS_INCOMPAT_SEALED_VOLUME |
               APFS_INCOMPAT_NORMALIZATION_INSENSITIVE,
               features=APFS_FEATURE_HARDLINK_MAP_RECORDS, role=1, sealed=True)
    v.add_dir(2, "usr", 16)
    v.add_file(2, "hello.txt", 17, b"sealed hello\n")
    v.add_file(16, "lib.txt", 18, b"sealed library payload\n" * 30)
    v.add_file(16, "sparse.bin", 19, b"",
               chunks=[("data", b"HEAD" * 1024), ("hole", 1),
                       ("data", b"TAIL" * 1024)])
    v.add_symlink(2, "link", 20, "usr/lib.txt")
    for i in range(40):
        v.add_file(16, "mod%02d.txt" % i, 21 + i, ("module %d\n" % i).encode())
    v.build(c)
    c.save(path)


def build_multi(path):
    c = Container(262144, uuid=bytes(range(0x40, 0x50)))
    v1 = Volume("Data", incompat=APFS_INCOMPAT_CASE_INSENSITIVE)
    v1.add_dir(2, "shared", 16)
    v1.add_file(2, "who.txt", 17, b"volume one\n")
    v1.add_file(16, "CaseName.txt", 18, b"mixed case\n")
    v1.build(c)
    v2 = Volume("Data", incompat=APFS_INCOMPAT_NORMALIZATION_INSENSITIVE)
    v2.add_dir(2, "shared", 16)
    v2.add_file(2, "who.txt", 17, b"volume two\n")
    v2.add_file(16, "CaseName.txt", 18, b"second mixed case\n")
    v2.build(c)
    c.save(path)


def build_encrypted(path):
    c = Container(16384, uuid=bytes(range(0x50, 0x60)))
    v = Volume("Locked", flags=0, skip_trees=True)
    v.add_file(2, "secret.txt", 16, b"never visible\n")
    v.build(c)
    c.save(path)


def build_abs_plain(path):
    """Image with an absolute-offset plain resource fork (type 10)."""
    c = Container(16384, uuid=bytes(range(0x60, 0x70)))
    v = Volume("Plain")
    data = b"plain resource fork payload " * 100
    rsrc = build_abs_rsrc(10, data, None)
    v.add_file(2, "plain_rsrc.txt", 16, b"", compressed=dict(
        algo=10, xattr=decmpfs_attr(10, len(data)), rsrc=rsrc,
        has_uncompressed=True, uncompressed_size=len(data)))
    v.build(c)
    c.save(path)


SYS_INO_MARK = 0x0800_0000_0000_0000


def build_volgrp(path):
    """macOS 11+ system/data volume group: both superblocks carry
    VOLGRP_SYSTEM_INO_SPACE, root inode stays 2, and non-reserved inodes on
    the system volume have bit 59 set.  The data volume uses normal inodes."""
    c = Container(262144, uuid=bytes(range(0x70, 0x80)))
    v_sys = Volume("System", incompat=APFS_INCOMPAT_CASE_INSENSITIVE,
                   features=APFS_FEATURE_HARDLINK_MAP_RECORDS |
                            APFS_FEATURE_VOLGRP_SYSTEM_INO_SPACE,
                   role=0x1)
    v_sys.add_file(2, "hello.txt", SYS_INO_MARK | 16, b"system hello\n")
    v_sys.add_dir(2, "usr", SYS_INO_MARK | 17)
    v_sys.add_file(SYS_INO_MARK | 17, "lib.txt", SYS_INO_MARK | 18,
                   b"system library\n")
    v_sys.build(c)
    v_data = Volume("Data", incompat=APFS_INCOMPAT_CASE_INSENSITIVE,
                    features=APFS_FEATURE_HARDLINK_MAP_RECORDS, role=0x40)
    v_data.add_dir(2, "Users", 16)
    v_data.add_file(16, "note.txt", 17, b"user data\n")
    v_data.build(c)
    c.save(path)


def build_biginode(path):
    """A single file whose inode number has bit 59 set (no small collision)."""
    c = Container(16384, uuid=bytes(range(0x80, 0x90)))
    v = Volume("Data", incompat=APFS_INCOMPAT_CASE_INSENSITIVE)
    v.add_file(2, "big.txt", SYS_INO_MARK | 16, b"big inode payload\n")
    v.build(c)
    c.save(path)


def build_collide(path):
    """Two files whose inode numbers share the same low 32 bits."""
    c = Container(16384, uuid=bytes(range(0x90, 0xA0)))
    v = Volume("Data", incompat=APFS_INCOMPAT_CASE_INSENSITIVE)
    v.add_file(2, "small.txt", 16, b"small contents\n")
    v.add_file(2, "victim.txt", SYS_INO_MARK | 16,
               b"victim contents are much longer\n")
    v.build(c)
    c.save(path)


def build_unicode(path):
    """NFD name on disk; lookups should match NFC and uppercase queries."""
    c = Container(16384, uuid=bytes(range(0xA0, 0xB0)))
    v = Volume("Data", incompat=APFS_INCOMPAT_CASE_INSENSITIVE)
    v.add_file(2, "cafe\u0301.txt", 16, b"unicode payload\n")
    v.build(c)
    c.save(path)


def build_huge_size(path):
    """Sparse file whose DSTREAM size is above 1 GiB (read_file guard)."""
    c = Container(16384, uuid=bytes(range(0xB0, 0xC0)))
    v = Volume("Data", incompat=APFS_INCOMPAT_CASE_INSENSITIVE)
    hole_blocks = (1 << 20) + 16  # 4 GiB + 64 KiB
    v.add_file(2, "huge.bin", 16, b"", chunks=[("hole", hole_blocks)])
    v.build(c)
    c.save(path)


def build_cmp_huge(path):
    """Inline decmpfs header claiming 512 GiB (decompression guard)."""
    c = Container(16384, uuid=bytes(range(0xC0, 0xD0)))
    v = Volume("Data", incompat=APFS_INCOMPAT_CASE_INSENSITIVE)
    huge = 1 << 39
    v.add_file(2, "cmpbig.txt", 16, b"", compressed=dict(
        algo=11, xattr=decmpfs_attr(11, huge, b"\xff" + b"A" * 32),
        has_uncompressed=False))
    v.build(c)
    c.save(path)


def build_xattr_huge(path):
    """xattr data-stream record claiming 1 TiB with no backing extents."""
    c = Container(16384, uuid=bytes(range(0xD0, 0xE0)))
    v = Volume("Data", incompat=APFS_INCOMPAT_CASE_INSENSITIVE)
    v.add_file(2, "xattr.bin", 16, b"tiny file\n",
               xattrs=[("user.big", 1 << 40, "claim")])
    v.build(c)
    c.save(path)


def make_all(outdir):
    os.makedirs(outdir, exist_ok=True)
    build_basic(os.path.join(outdir, "apfs_basic.img"))
    build_sealed(os.path.join(outdir, "apfs_sealed.img"))
    build_multi(os.path.join(outdir, "apfs_multi.img"))
    build_encrypted(os.path.join(outdir, "apfs_encrypted.img"))
    build_abs_plain(os.path.join(outdir, "apfs_plain_rsrc.img"))
    build_volgrp(os.path.join(outdir, "apfs_group.img"))
    build_biginode(os.path.join(outdir, "apfs_biginode.img"))
    build_collide(os.path.join(outdir, "apfs_collide.img"))
    build_unicode(os.path.join(outdir, "apfs_unicode.img"))
    build_huge_size(os.path.join(outdir, "apfs_huge_size.img"))
    build_cmp_huge(os.path.join(outdir, "apfs_cmp_huge.img"))
    build_xattr_huge(os.path.join(outdir, "apfs_xattr_huge.img"))


if __name__ == "__main__":
    make_all(sys.argv[1] if len(sys.argv) > 1 else ".")
