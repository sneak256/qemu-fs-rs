// SPDX-License-Identifier: GPL-2.0-or-later
//! Read-only APFS reader (iOS / macOS disk images).
//!
//! A container is exposed as a synthetic root directory whose entries are the
//! volumes (`/<volname>/...`).  Supported: unencrypted volumes, sealed system
//! volumes (hashed B-tree catalog + file-extent tree, including the 16 KiB
//! sealed snapshot superblock layout), directories, regular files with
//! fragmented / sparse extents, symbolic links, extended attributes and
//! transparently compressed files (decmpfs types 1/3/4/7/8/9/10/11/12/13/14).
//! Encrypted volumes, fusion containers and multi-block B-tree nodes are
//! rejected with a clear error.
//!
//! The format was implemented from Apple's "Apple File System Reference"
//! (2020-06-22); checksums are verified on every metadata block that carries
//! an object header.

use crate::fs::UnifiedEntry;
use crate::io::*;
use unicode_casefold::UnicodeCaseFold;
use unicode_normalization::UnicodeNormalization;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

const NX_MAGIC: u32 = 0x4253_584e; // "NXSB" little-endian
const DECMPFS_MAGIC: u32 = 0x636d_7066; // "fpmc" on disk
const OBJ_TYPE_MASK: u32 = 0x0000_ffff;
const OBJ_STORAGETYPE_MASK: u32 = 0xc000_0000;
const OBJ_PHYSICAL: u32 = 0x4000_0000;
const OBJECT_TYPE_NX_SUPERBLOCK: u32 = 0x01;
const OBJECT_TYPE_BTREE: u32 = 0x02;
const OBJECT_TYPE_OMAP: u32 = 0x0b;

const OMAP_VAL_DELETED: u32 = 0x1;
const OMAP_VAL_ENCRYPTED: u32 = 0x4;
const OMAP_VAL_NOHEADER: u32 = 0x8;

const BTNODE_ROOT: u16 = 0x1;
const BTNODE_FIXED_KV_SIZE: u16 = 0x4;
const BTREE_HASHED: u32 = 0x80;
const BTREE_NOHEADER: u32 = 0x100;

const OBJ_ID_MASK: u64 = 0x0fff_ffff_ffff_ffff;
const OBJ_TYPE_SHIFT: u32 = 60;

const APFS_TYPE_INODE: u64 = 3;
const APFS_TYPE_XATTR: u64 = 4;
const APFS_TYPE_FILE_EXTENT: u64 = 8;
const APFS_TYPE_DIR_REC: u64 = 9;

const ROOT_DIR_INO_NUM: u64 = 2;

const APFS_INCOMPAT_CASE_INSENSITIVE: u64 = 0x1;
const APFS_INCOMPAT_NORMALIZATION_INSENSITIVE: u64 = 0x8;
const APFS_INCOMPAT_SEALED_VOLUME: u64 = 0x20;
const APFS_FS_UNENCRYPTED: u64 = 0x1;

const INODE_HAS_UNCOMPRESSED_SIZE: u64 = 0x0004_0000;
const APFS_UF_COMPRESSED: u32 = 0x20;

const INO_EXT_TYPE_NAME: u8 = 4;
const INO_EXT_TYPE_DSTREAM: u8 = 8;

const XATTR_DATA_STREAM: u16 = 0x0001;
const XATTR_DATA_EMBEDDED: u16 = 0x0002;

const SYMLINK_EA: &str = "com.apple.fs.symlink";
const DECMPFS_EA: &str = "com.apple.decmpfs";
const RSRC_FORK_EA: &str = "com.apple.ResourceFork";

const MODE_S_IFMT: u16 = 0o170000;
const MODE_S_IFDIR: u16 = 0o040000;
const MODE_S_IFREG: u16 = 0o100000;
const MODE_S_IFLNK: u16 = 0o120000;

const FILE_EXTENT_LEN_MASK: u64 = 0x00ff_ffff_ffff_ffff;

const MAX_BTREE_DEPTH: usize = 12;
const DECMPFS_CHUNK: u64 = 65536;
/// `read_file()` refuses larger files (same guard as ext4); callers must use
/// `read_range()` for them.
const MAX_READ_FILE: u64 = 1 << 30;
/// decmpfs inline payloads live in a single xattr (a few KiB in practice);
/// cap what we will decompress in one shot so a corrupt header cannot make
/// the host allocate terabytes.  Resource-fork chunks stay <= 64 KiB.
const MAX_INLINE_DECMPFS: u64 = 16 << 20;
const MAX_DECMPFS_EXPECTED: usize = 16 << 20;
/// xattr data streams are read into one `Vec<u8>`; cap the size so corrupt
/// stream records cannot trigger multi-GiB allocations (OOM abort).
const MAX_XATTR_STREAM: u64 = 64 << 20;

pub struct Apfs {
    dev: Arc<dyn BlockDevice>,
    block_size: u64,
    block_count: u64,
    xid: u64,
    uuid: [u8; 16],
    volumes: Vec<Volume>,
    cache: Mutex<HashMap<u64, Arc<Vec<u8>>>>,
}

struct Volume {
    index: usize,
    name: String,
    uuid: [u8; 16],
    role: u16,
    sealed: bool,
    encrypted: bool,
    state: VolState,
}

enum VolState {
    Ready(VolTrees),
    Unavailable(String),
}

#[derive(Clone)]
struct VolTrees {
    fs: BTree,
    fext: Option<BTree>,
    hashed_drec: bool,
    case_insensitive: bool,
}

#[derive(Clone)]
struct Omap {
    tree: BTree,
}

#[derive(Clone)]
struct BTree {
    root_paddr: u64,
    /// Object id of the root node; hashed (sealed) catalogs store child node
    /// ids as offsets from this value.
    root_oid: u64,
    xid: u64,
    key_size: u32,
    val_size: u32,
    hashed: bool,
    headerless: bool,
    space: Space,
}

#[derive(Clone)]
enum Space {
    Physical,
    Virtual(Arc<Omap>),
}

struct OmapVal {
    flags: u32,
    #[allow(dead_code)]
    size: u32,
    paddr: u64,
}

struct NodeView {
    buf: Arc<Vec<u8>>,
    flags: u16,
    level: u16,
    nkeys: u32,
    toc: usize,
    keys_start: usize,
    vals_end: usize,
}

#[derive(Clone)]
struct Inode {
    ino: u64,
    private_id: u64,
    mode: u16,
    mtime_ns: u64,
    internal_flags: u64,
    bsd_flags: u32,
    nlink: i32,
    uncompressed_size: u64,
    ds_size: Option<u64>,
}

impl Inode {
    fn is_dir(&self) -> bool {
        self.mode & MODE_S_IFMT == MODE_S_IFDIR
    }
    fn is_symlink(&self) -> bool {
        self.mode & MODE_S_IFMT == MODE_S_IFLNK
    }
    fn is_reg(&self) -> bool {
        self.mode & MODE_S_IFMT == MODE_S_IFREG
    }
}

struct Extent {
    logical: u64,
    len: u64,
    phys: u64,
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn trim_nuls(b: &[u8]) -> &[u8] {
    let mut end = b.len();
    while end > 0 && b[end - 1] == 0 {
        end -= 1;
    }
    &b[..end]
}

fn cstr_bytes(b: &[u8]) -> &[u8] {
    match b.iter().position(|&c| c == 0) {
        Some(i) => &b[..i],
        None => b,
    }
}

/// Fletcher-64 checksum used by APFS objects: the first 8 bytes (o_cksum)
/// are treated as zero.
fn fletcher64(block: &[u8]) -> u64 {
    let mut sum1: u64 = 0;
    let mut sum2: u64 = 0;
    for (i, c) in block.chunks_exact(4).enumerate() {
        let w = if i < 2 { 0u64 } else { rd_le32(c, 0) as u64 };
        sum1 = sum1.wrapping_add(w);
        sum2 = sum2.wrapping_add(sum1);
    }
    let c1 = 0xffff_ffffu64 - (sum1.wrapping_add(sum2) % 0xffff_ffffu64);
    let c2 = 0xffff_ffffu64 - (sum1.wrapping_add(c1) % 0xffff_ffffu64);
    (c2 << 32) | c1
}

fn checksum_ok(block: &[u8]) -> bool {
    block.len() >= 8 && rd_le64(block, 0) == fletcher64(block)
}

impl Apfs {
    pub fn open(dev: Arc<dyn BlockDevice>) -> Result<Self> {
        if dev.size() < 4096 {
            return Err(Error::new("apfs: image is too small to hold a container superblock"));
        }
        let head = read_vec(&*dev, 0, 4096)?;
        if rd_le32(&head, 0x20) != NX_MAGIC {
            return Err(Error::new("apfs: bad container superblock magic"));
        }
        let block_size = rd_le32(&head, 0x24) as u64;
        if block_size < 4096 || block_size > 65536 || !block_size.is_power_of_two() {
            return Err(Error::new(format!(
                "apfs: invalid container block size {block_size}"
            )));
        }
        let block_count = rd_le64(&head, 0x28);
        if block_count == 0 || block_count.checked_mul(block_size).is_none() {
            return Err(Error::new("apfs: invalid container block count"));
        }
        let need = block_count * block_size;
        if need > dev.size() {
            return Err(Error::new(format!(
                "apfs: image is truncated (container needs {need} bytes, device has {})",
                dev.size()
            )));
        }
        let bs = block_size as usize;

        let b0 = read_vec(&*dev, 0, bs)?;
        if rd_le32(&b0, 0x20) != NX_MAGIC {
            return Err(Error::new("apfs: bad container superblock magic"));
        }

        // The live superblock is the newest valid NXSB inside the checkpoint
        // descriptor area; block 0 can be stale.
        let mut best: Option<(u64, Vec<u8>)> = None;
        let mut consider = |buf: Vec<u8>| {
            if buf.len() != bs || !checksum_ok(&buf) {
                return;
            }
            if rd_le32(&buf, 0x18) & OBJ_TYPE_MASK != OBJECT_TYPE_NX_SUPERBLOCK {
                return;
            }
            if rd_le32(&buf, 0x20) != NX_MAGIC {
                return;
            }
            if rd_le32(&buf, 0x24) as u64 != block_size || rd_le64(&buf, 0x28) != block_count {
                return;
            }
            let xid = rd_le64(&buf, 0x10);
            if best.as_ref().map(|(bx, _)| xid > *bx).unwrap_or(true) {
                best = Some((xid, buf));
            }
        };
        consider(b0);

        let xp_desc_raw = rd_le32(&head, 0x68);
        if xp_desc_raw & 0x8000_0000 == 0 {
            let xp_desc_blocks = xp_desc_raw as u64;
            let xp_desc_base = rd_le64(&head, 0x70);
            if xp_desc_blocks > 0 && xp_desc_blocks <= 1 << 24 {
                let mut b = xp_desc_base;
                let end = xp_desc_base.saturating_add(xp_desc_blocks).min(block_count);
                while b < end {
                    if let Ok(buf) = read_vec(&*dev, b * block_size, bs) {
                        consider(buf);
                    }
                    b += 1;
                }
            }
        }

        let (xid, nx) = best
            .ok_or_else(|| Error::new("apfs: no valid checkpoint superblock found"))?;
        let mut uuid = [0u8; 16];
        uuid.copy_from_slice(&nx[0x48..0x58]);

        let mut apfs = Apfs {
            dev,
            block_size,
            block_count,
            xid,
            uuid,
            volumes: Vec::new(),
            cache: Mutex::new(HashMap::new()),
        };

        let nx_omap_oid = rd_le64(&nx, 0xa0);
        let nx_next_xid = rd_le64(&nx, 0x60);
        if nx_omap_oid == 0 {
            return Err(Error::new("apfs: container has no object map"));
        }
        let container_omap = apfs.open_omap(nx_omap_oid, xid)?;

        let max_fs = (rd_le32(&nx, 0xb4) as usize).min(100);
        let mut used_names: HashSet<String> = HashSet::new();
        for i in 0..max_fs {
            let fs_oid = rd_le64(&nx, 0xb8 + 8 * i);
            if fs_oid == 0 {
                continue;
            }
            let om = match apfs.omap_lookup(&container_omap, fs_oid, xid) {
                Ok(Some(v)) => v,
                Ok(None) => continue,
                Err(e) => {
                    // Keep the container browsable even if one volume's map
                    // entry is damaged.
                    eprintln!("apfs: cannot map volume {i}: {e}");
                    continue;
                }
            };
            if om.flags & OMAP_VAL_ENCRYPTED != 0 {
                // The volume superblock itself is not encrypted in APFS, only
                // its metadata tree is; if this flag is set we cannot read it.
            }
            let sb = match apfs.read_phys_block(om.paddr) {
                Ok(b) => b,
                Err(e) => {
                    eprintln!("apfs: cannot read volume {i} superblock: {e}");
                    continue;
                }
            };
            if !checksum_ok(&sb) || &sb[0x20..0x24] != b"APSB" {
                eprintln!("apfs: volume {i} superblock at block {} is invalid", om.paddr);
                continue;
            }
            let _ = nx_next_xid;
            apfs.push_volume(i, &sb, &mut used_names)?;
        }

        Ok(apfs)
    }

    fn push_volume(
        &mut self,
        index: usize,
        sb: &[u8],
        used_names: &mut HashSet<String>,
    ) -> Result<()> {
        let bs = self.block_size as usize;
        if sb.len() < bs || sb.len() < 0x420 {
            return Err(Error::new("apfs: volume superblock is too small"));
        }
        let sb_xid = rd_le64(sb, 0x10);
        let incompat = rd_le64(sb, 0x38);
        let flags = rd_le64(sb, 0x108);
        let role = rd_le16(sb, 0x3c4);
        let mut vuuid = [0u8; 16];
        vuuid.copy_from_slice(&sb[0xf0..0x100]);
        let raw_name = String::from_utf8_lossy(cstr_bytes(&sb[0x2c0..0x3c0])).into_owned();
        let sanitized = raw_name.replace('/', "_");
        let base = if sanitized.is_empty() || sanitized == "." || sanitized == ".." {
            format!("volume{index}")
        } else {
            sanitized
        };
        let mut name = base.clone();
        let mut k = 1;
        while used_names.contains(&name) {
            name = format!("{base}#{k}");
            k += 1;
        }
        used_names.insert(name.clone());

        // The volume root inode is always 2.  VOLGRP_SYSTEM_INO_SPACE only
        // adds the high-bit mark to non-reserved inodes on the system volume
        // of a volume group; applying it to the root made the catalog lookup
        // miss the root entry on macOS 11+ system/data volume groups.
        let sealed = incompat & APFS_INCOMPAT_SEALED_VOLUME != 0;
        let encrypted = (flags & 3) != APFS_FS_UNENCRYPTED;

        let state = if encrypted {
            VolState::Unavailable(format!(
                "apfs: volume '{name}' is encrypted; encrypted APFS volumes are not supported"
            ))
        } else {
            match self.open_volume_trees(sb, sb_xid, incompat) {
                Ok(t) => VolState::Ready(t),
                Err(e) => VolState::Unavailable(e.msg),
            }
        };

        self.volumes.push(Volume {
            index,
            name,
            uuid: vuuid,
            role,
            sealed,
            encrypted,
            state,
        });
        Ok(())
    }

    fn open_volume_trees(&self, sb: &[u8], sb_xid: u64, incompat: u64) -> Result<VolTrees> {
        let omap_oid = rd_le64(sb, 0x80);
        let root_oid = rd_le64(sb, 0x88);
        let fext_oid = rd_le64(sb, 0x408);
        if omap_oid == 0 || root_oid == 0 {
            return Err(Error::new("apfs: volume has no object map or root tree"));
        }
        let omap = Arc::new(self.open_omap(omap_oid, sb_xid)?);
        let fs = self.open_virtual_btree(omap.clone(), root_oid, sb_xid)?;
        let sealed = incompat & APFS_INCOMPAT_SEALED_VOLUME != 0;
        let fext = if sealed && fext_oid != 0 {
            Some(self.open_physical_btree(fext_oid, sb_xid)?)
        } else {
            None
        };
        let hashed_drec =
            incompat & (APFS_INCOMPAT_CASE_INSENSITIVE | APFS_INCOMPAT_NORMALIZATION_INSENSITIVE) != 0;
        Ok(VolTrees {
            fs,
            fext,
            hashed_drec,
            case_insensitive: incompat & APFS_INCOMPAT_CASE_INSENSITIVE != 0,
        })
    }

    // ---------------------------------------------------------------- blocks

    fn read_phys_block(&self, paddr: u64) -> Result<Arc<Vec<u8>>> {
        if paddr >= self.block_count {
            return Err(Error::new(format!(
                "apfs: block address {paddr} is outside the container ({} blocks)",
                self.block_count
            )));
        }
        {
            let cache = self.cache.lock().unwrap();
            if let Some(b) = cache.get(&paddr) {
                return Ok(b.clone());
            }
        }
        let buf = Arc::new(read_vec(&*self.dev, paddr * self.block_size, self.block_size as usize)?);
        let mut cache = self.cache.lock().unwrap();
        if cache.len() >= 1024 {
            cache.clear();
        }
        cache.insert(paddr, buf.clone());
        Ok(buf)
    }

    fn open_omap(&self, omap_paddr: u64, xid: u64) -> Result<Omap> {
        let buf = self.read_phys_block(omap_paddr)?;
        if !checksum_ok(&buf) {
            return Err(Error::new(format!(
                "apfs: checksum mismatch in object map at block {omap_paddr}"
            )));
        }
        let otype = rd_le32(&buf, 0x18);
        if otype & OBJ_TYPE_MASK != OBJECT_TYPE_OMAP {
            return Err(Error::new(format!(
                "apfs: object at block {omap_paddr} is not an object map (type {:#x})",
                otype
            )));
        }
        let tree_type = rd_le32(&buf, 0x28);
        let tree_oid = rd_le64(&buf, 0x30);
        if tree_type & OBJ_TYPE_MASK != OBJECT_TYPE_BTREE
            || tree_type & OBJ_STORAGETYPE_MASK != OBJ_PHYSICAL
        {
            return Err(Error::new(format!(
                "apfs: unsupported object map tree type {tree_type:#x}"
            )));
        }
        let tree = self.open_physical_btree(tree_oid, xid)?;
        Ok(Omap { tree })
    }

    fn parse_btree_info(&self, buf: &[u8], headerless: bool) -> Result<(u32, u32, u32)> {
        let bs = self.block_size as usize;
        if buf.len() != bs || bs < 64 {
            return Err(Error::new("apfs: short b-tree root node"));
        }
        if !headerless {
            if !checksum_ok(buf) {
                return Err(Error::new("apfs: checksum mismatch in b-tree root node"));
            }
            let otype = rd_le32(buf, 0x18);
            if otype & OBJ_TYPE_MASK != OBJECT_TYPE_BTREE {
                return Err(Error::new(format!(
                    "apfs: b-tree root has wrong object type {otype:#x}"
                )));
            }
        }
        let footer = bs - 40;
        let flags = rd_le32(buf, footer);
        let node_size = rd_le32(buf, footer + 4);
        let key_size = rd_le32(buf, footer + 8);
        let val_size = rd_le32(buf, footer + 12);
        if node_size as usize != bs {
            return Err(Error::new(format!(
                "apfs: b-tree nodes of {node_size} bytes (block size {bs}) are not supported"
            )));
        }
        let nflags = rd_le16(buf, 0x20);
        if nflags & BTNODE_ROOT == 0 {
            return Err(Error::new("apfs: b-tree root node is not marked as root"));
        }
        Ok((flags, key_size, val_size))
    }

    fn open_physical_btree(&self, root_paddr: u64, xid: u64) -> Result<BTree> {
        let buf = self.read_phys_block(root_paddr)?;
        let (flags, key_size, val_size) = self.parse_btree_info(&buf, false)?;
        let hashed = flags & BTREE_HASHED != 0;
        let headerless = flags & BTREE_NOHEADER != 0 || hashed;
        Ok(BTree {
            root_paddr,
            root_oid: root_paddr,
            xid,
            key_size,
            val_size,
            hashed,
            headerless,
            space: Space::Physical,
        })
    }

    fn open_virtual_btree(&self, omap: Arc<Omap>, root_oid: u64, xid: u64) -> Result<BTree> {
        let om = self
            .omap_lookup(&omap, root_oid, xid)?
            .ok_or_else(|| Error::new(format!("apfs: root tree oid {root_oid} is not in the volume object map")))?;
        if om.flags & OMAP_VAL_ENCRYPTED != 0 {
            return Err(Error::new("apfs: encrypted metadata is not supported"));
        }
        let headerless = om.flags & OMAP_VAL_NOHEADER != 0;
        let buf = self.read_phys_block(om.paddr)?;
        let (flags, key_size, val_size) = self.parse_btree_info(&buf, headerless)?;
        let hashed = flags & BTREE_HASHED != 0;
        let headerless = headerless || flags & BTREE_NOHEADER != 0 || hashed;
        Ok(BTree {
            root_paddr: om.paddr,
            root_oid,
            xid,
            key_size,
            val_size,
            hashed,
            headerless,
            space: Space::Virtual(omap),
        })
    }

    fn resolve_tree_node(&self, tree: &BTree, oid: u64) -> Result<(u64, bool)> {
        match &tree.space {
            Space::Physical => Ok((oid, tree.headerless)),
            Space::Virtual(omap) => {
                let om = self.omap_lookup(omap, oid, tree.xid)?.ok_or_else(|| {
                    Error::new(format!("apfs: b-tree node oid {oid} is not in the object map"))
                })?;
                if om.flags & OMAP_VAL_ENCRYPTED != 0 {
                    return Err(Error::new("apfs: encrypted metadata is not supported"));
                }
                let hl = tree.headerless || om.flags & OMAP_VAL_NOHEADER != 0;
                Ok((om.paddr, hl))
            }
        }
    }

    fn load_node(&self, _tree: &BTree, paddr: u64, headerless: bool) -> Result<NodeView> {
        let buf = self.read_phys_block(paddr)?;
        let bs = self.block_size as usize;
        if buf.len() != bs {
            return Err(Error::new("apfs: short b-tree node"));
        }
        if !headerless && !checksum_ok(&buf) {
            return Err(Error::new(format!(
                "apfs: checksum mismatch in b-tree node at block {paddr}"
            )));
        }
        let flags = rd_le16(&buf, 0x20);
        let level = rd_le16(&buf, 0x22);
        let nkeys = rd_le32(&buf, 0x24);
        let tso = rd_le16(&buf, 0x28) as usize;
        let tsl = rd_le16(&buf, 0x2a) as usize;
        let is_root = flags & BTNODE_ROOT != 0;
        let toc = 0x38usize.checked_add(tso).ok_or_else(|| Error::new("apfs: bad b-tree toc"))?;
        let keys_start = toc.checked_add(tsl).ok_or_else(|| Error::new("apfs: bad b-tree key area"))?;
        let vals_end = bs
            .checked_sub(if is_root { 40 } else { 0 })
            .ok_or_else(|| Error::new("apfs: bad b-tree node"))?;
        if keys_start > vals_end || toc > bs || nkeys as usize > bs {
            return Err(Error::new("apfs: corrupted b-tree node layout"));
        }
        Ok(NodeView {
            buf,
            flags,
            level,
            nkeys,
            toc,
            keys_start,
            vals_end,
        })
    }

    /// Returns (key, value) for entry `i`; the value is None for ghost
    /// entries (BTOFF_INVALID).
    fn node_entry(&self, tree: &BTree, nv: &NodeView, i: usize) -> Result<(Vec<u8>, Option<Vec<u8>>)> {
        if i >= nv.nkeys as usize {
            return Err(Error::new("apfs: b-tree entry index out of range"));
        }
        let bs = self.block_size as usize;
        let (ko, kl, vo, vl) = if nv.flags & BTNODE_FIXED_KV_SIZE != 0 {
            let off = nv.toc + i * 4;
            if off + 4 > bs {
                return Err(Error::new("apfs: b-tree toc out of bounds"));
            }
            let k = rd_le16(&nv.buf, off) as usize;
            let v = rd_le16(&nv.buf, off + 2);
            let kl = tree.key_size as usize;
            let ko = nv.keys_start + k;
            if v == 0xffff {
                (ko, kl, 0usize, 0usize)
            } else {
                let vl = if nv.level > 0 {
                    if tree.hashed {
                        72
                    } else {
                        8
                    }
                } else {
                    tree.val_size as usize
                };
                let vo = nv
                    .vals_end
                    .checked_sub(v as usize)
                    .ok_or_else(|| Error::new("apfs: b-tree value offset out of bounds"))?;
                (ko, kl, vo, vl)
            }
        } else {
            let off = nv.toc + i * 8;
            if off + 8 > bs {
                return Err(Error::new("apfs: b-tree toc out of bounds"));
            }
            let koff = rd_le16(&nv.buf, off) as usize;
            let kl = rd_le16(&nv.buf, off + 2) as usize;
            let voff = rd_le16(&nv.buf, off + 4);
            let vl = rd_le16(&nv.buf, off + 6) as usize;
            let ko = nv.keys_start + koff;
            if voff == 0xffff {
                (ko, kl, 0usize, 0usize)
            } else {
                let vo = nv
                    .vals_end
                    .checked_sub(voff as usize)
                    .ok_or_else(|| Error::new("apfs: b-tree value offset out of bounds"))?;
                (ko, kl, vo, vl)
            }
        };
        if ko.checked_add(kl).map(|e| e > bs).unwrap_or(true) {
            return Err(Error::new("apfs: b-tree key out of bounds"));
        }
        let val = if vl == 0 && vo == 0 {
            None
        } else {
            if vo.checked_add(vl).map(|e| e > nv.vals_end).unwrap_or(true) || vo < nv.keys_start {
                return Err(Error::new("apfs: b-tree value out of bounds"));
            }
            Some(nv.buf[vo..vo + vl].to_vec())
        };
        Ok((nv.buf[ko..ko + kl].to_vec(), val))
    }

    // ------------------------------------------------------------------ omap

    fn omap_lookup(&self, om: &Omap, oid: u64, xid: u64) -> Result<Option<OmapVal>> {
        let mut paddr = om.tree.root_paddr;
        let mut depth = 0usize;
        loop {
            depth += 1;
            if depth > MAX_BTREE_DEPTH {
                return Err(Error::new("apfs: object map tree is too deep"));
            }
            let nv = self.load_node(&om.tree, paddr, false)?;
            let n = nv.nkeys as usize;
            if n == 0 {
                return Ok(None);
            }
            let mut best: Option<usize> = None;
            let mut lo: isize = 0;
            let mut hi: isize = n as isize - 1;
            while lo <= hi {
                let mid = ((lo + hi) / 2) as usize;
                let (k, _) = self.node_entry(&om.tree, &nv, mid)?;
                if k.len() < 16 {
                    return Err(Error::new("apfs: short object map key"));
                }
                let key = (rd_le64(&k, 0), rd_le64(&k, 8));
                if key <= (oid, xid) {
                    best = Some(mid);
                    lo = mid as isize + 1;
                } else {
                    hi = mid as isize - 1;
                }
            }
            let Some(bi) = best else {
                return Ok(None);
            };
            let (k, vopt) = self.node_entry(&om.tree, &nv, bi)?;
            if nv.level > 0 {
                let v = vopt.ok_or_else(|| Error::new("apfs: object map index entry has no value"))?;
                if v.len() < 8 {
                    return Err(Error::new("apfs: short object map index value"));
                }
                paddr = rd_le64(&v, 0);
                continue;
            }
            let Some(v) = vopt else {
                return Ok(None);
            };
            if k.len() < 16 || v.len() < 16 {
                return Err(Error::new("apfs: short object map record"));
            }
            if rd_le64(&k, 0) != oid {
                return Ok(None);
            }
            let flags = rd_le32(&v, 0);
            let size = rd_le32(&v, 4);
            let paddr = rd_le64(&v, 8);
            if flags & OMAP_VAL_DELETED != 0 || paddr == 0 {
                return Ok(None);
            }
            return Ok(Some(OmapVal { flags, size, paddr }));
        }
    }

    // ---------------------------------------------------------- catalog scans

    fn catalog_prefix(key: &[u8]) -> Result<(u64, u64)> {
        if key.len() < 8 {
            return Err(Error::new("apfs: short catalog key"));
        }
        let h = rd_le64(key, 0);
        Ok((h & OBJ_ID_MASK, h >> OBJ_TYPE_SHIFT))
    }

    fn scan_catalog(&self, tree: &BTree, oid: u64, typ: u64) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        let mut out = Vec::new();
        self.scan_catalog_node(tree, tree.root_paddr, tree.headerless, (oid, typ), &mut out, 0)?;
        Ok(out)
    }

    fn scan_catalog_node(
        &self,
        tree: &BTree,
        paddr: u64,
        headerless: bool,
        target: (u64, u64),
        out: &mut Vec<(Vec<u8>, Vec<u8>)>,
        depth: usize,
    ) -> Result<()> {
        if depth > MAX_BTREE_DEPTH {
            return Err(Error::new("apfs: b-tree is too deep"));
        }
        let nv = self.load_node(tree, paddr, headerless)?;
        let n = nv.nkeys as usize;
        if nv.level == 0 {
            for i in 0..n {
                let (k, v) = self.node_entry(tree, &nv, i)?;
                let p = Self::catalog_prefix(&k)?;
                if p < target {
                    continue;
                }
                if p > target {
                    break;
                }
                if let Some(v) = v {
                    out.push((k, v));
                }
            }
            return Ok(());
        }
        for i in 0..n {
            let (k, _) = self.node_entry(tree, &nv, i)?;
            let p = Self::catalog_prefix(&k)?;
            if p > target {
                break;
            }
            if i + 1 < n {
                let (kn, _) = self.node_entry(tree, &nv, i + 1)?;
                let pn = Self::catalog_prefix(&kn)?;
                if pn < target {
                    continue;
                }
            }
            let (_, vopt) = self.node_entry(tree, &nv, i)?;
            let Some(v) = vopt else { continue };
            if v.len() < 8 {
                return Err(Error::new("apfs: short b-tree index value"));
            }
            let mut child_oid = rd_le64(&v, 0);
            if tree.hashed {
                child_oid = child_oid.wrapping_add(tree.root_oid);
            }
            let (cpaddr, chl) = self.resolve_tree_node(tree, child_oid)?;
            self.scan_catalog_node(tree, cpaddr, chl, target, out, depth + 1)?;
        }
        Ok(())
    }

    fn scan_fext_prefix(&self, tree: &BTree, pid: u64) -> Result<Vec<(u64, u64, u64)>> {
        let mut out = Vec::new();
        self.scan_fext_node(tree, tree.root_paddr, tree.headerless, pid, &mut out, 0)?;
        Ok(out)
    }

    fn scan_fext_node(
        &self,
        tree: &BTree,
        paddr: u64,
        headerless: bool,
        pid: u64,
        out: &mut Vec<(u64, u64, u64)>,
        depth: usize,
    ) -> Result<()> {
        if depth > MAX_BTREE_DEPTH {
            return Err(Error::new("apfs: file extent tree is too deep"));
        }
        let nv = self.load_node(tree, paddr, headerless)?;
        let n = nv.nkeys as usize;
        if nv.level == 0 {
            for i in 0..n {
                let (k, v) = self.node_entry(tree, &nv, i)?;
                if k.len() < 16 {
                    continue;
                }
                let kpid = rd_le64(&k, 0);
                if kpid < pid {
                    continue;
                }
                if kpid > pid {
                    break;
                }
                let Some(v) = v else { continue };
                if v.len() < 16 {
                    return Err(Error::new("apfs: short file extent value"));
                }
                let logical = rd_le64(&k, 8);
                let len = rd_le64(&v, 0) & FILE_EXTENT_LEN_MASK;
                let phys = rd_le64(&v, 8);
                if len != 0 {
                    out.push((logical, len, phys));
                }
            }
            return Ok(());
        }
        for i in 0..n {
            let (k, _) = self.node_entry(tree, &nv, i)?;
            if k.len() < 8 {
                return Err(Error::new("apfs: short file extent tree key"));
            }
            let kpid = rd_le64(&k, 0);
            if kpid > pid {
                break;
            }
            if i + 1 < n {
                let (kn, _) = self.node_entry(tree, &nv, i + 1)?;
                if rd_le64(&kn, 0) < pid {
                    continue;
                }
            }
            let (_, vopt) = self.node_entry(tree, &nv, i)?;
            let Some(v) = vopt else { continue };
            if v.len() < 8 {
                return Err(Error::new("apfs: short file extent tree index value"));
            }
            let child = rd_le64(&v, 0);
            let (cpaddr, chl) = self.resolve_tree_node(tree, child)?;
            self.scan_fext_node(tree, cpaddr, chl, pid, out, depth + 1)?;
        }
        Ok(())
    }

    // ---------------------------------------------------------- volume entry

    fn ready<'a>(&'a self, vol: &'a Volume) -> Result<&'a VolTrees> {
        match &vol.state {
            VolState::Ready(t) => Ok(t),
            VolState::Unavailable(msg) => Err(Error::new(msg.clone())),
        }
    }

    fn volume_inode(&self, vol: &Volume, ino: u64) -> Result<Option<Inode>> {
        let trees = self.ready(vol)?;
        let entries = self.scan_catalog(&trees.fs, ino, APFS_TYPE_INODE)?;
        for (k, v) in entries {
            if k.len() < 8 || rd_le64(&k, 0) & OBJ_ID_MASK != ino {
                continue;
            }
            if v.len() < 92 {
                return Err(Error::new(format!("apfs: inode {ino} record is too short")));
            }
            let mut inode = Inode {
                ino,
                private_id: rd_le64(&v, 8),
                mtime_ns: rd_le64(&v, 24),
                internal_flags: rd_le64(&v, 48),
                nlink: rd_le32(&v, 56) as i32,
                bsd_flags: rd_le32(&v, 68),
                mode: rd_le16(&v, 80),
                uncompressed_size: rd_le64(&v, 84),
                ds_size: None,
            };
            if v.len() > 92 {
                for (xt, data) in self.parse_xfields(&v, 92)? {
                    match xt {
                        INO_EXT_TYPE_DSTREAM if data.len() >= 40 => {
                            inode.ds_size = Some(rd_le64(data, 0));
                        }
                        INO_EXT_TYPE_NAME => {}
                        _ => {}
                    }
                }
            }
            return Ok(Some(inode));
        }
        Ok(None)
    }

    fn parse_xfields<'a>(&self, buf: &'a [u8], start: usize) -> Result<Vec<(u8, &'a [u8])>> {
        if start >= buf.len() {
            return Ok(Vec::new());
        }
        let blob = &buf[start..];
        if blob.len() < 4 {
            return Ok(Vec::new());
        }
        let num = rd_le16(blob, 0) as usize;
        let hdr_end = 4 + num * 4;
        if hdr_end > blob.len() || num > 64 {
            return Err(Error::new("apfs: malformed extended fields"));
        }
        let mut data_off = hdr_end;
        let mut out = Vec::with_capacity(num);
        for i in 0..num {
            let f = &blob[4 + 4 * i..];
            let xt = f[0];
            let size = rd_le16(f, 2) as usize;
            let end = data_off
                .checked_add(size)
                .ok_or_else(|| Error::new("apfs: extended field overflow"))?;
            if end > blob.len() {
                return Err(Error::new("apfs: extended field out of bounds"));
            }
            out.push((xt, &blob[data_off..end]));
            data_off = data_off.checked_add((size + 7) & !7).ok_or_else(|| Error::new("apfs: extended field overflow"))?;
        }
        Ok(out)
    }

    fn xattr_names(&self, vol: &Volume, ino: u64) -> Result<Vec<String>> {
        let trees = self.ready(vol)?;
        let entries = self.scan_catalog(&trees.fs, ino, APFS_TYPE_XATTR)?;
        let mut names = Vec::new();
        for (k, _v) in entries {
            if k.len() < 10 {
                continue;
            }
            let nl = rd_le16(&k, 8) as usize;
            if 10 + nl > k.len() || nl == 0 {
                continue;
            }
            let raw = cstr_bytes(trim_nuls(&k[10..10 + nl]));
            names.push(String::from_utf8_lossy(raw).into_owned());
        }
        names.sort();
        names.dedup();
        Ok(names)
    }

    fn volume_xattr(&self, vol: &Volume, ino: u64, name: &str) -> Result<Option<Vec<u8>>> {
        let trees = self.ready(vol)?;
        let entries = self.scan_catalog(&trees.fs, ino, APFS_TYPE_XATTR)?;
        for (k, v) in entries {
            if k.len() < 10 {
                continue;
            }
            let nl = rd_le16(&k, 8) as usize;
            if 10 + nl > k.len() || nl == 0 {
                continue;
            }
            let raw = cstr_bytes(trim_nuls(&k[10..10 + nl]));
            if raw != name.as_bytes() {
                continue;
            }
            if v.len() < 4 {
                return Ok(None);
            }
            let flags = rd_le16(&v, 0);
            let xlen = rd_le16(&v, 2) as usize;
            let xend = (4 + xlen).min(v.len());
            let xdata = &v[4..xend];
            if flags & XATTR_DATA_STREAM != 0 {
                if xdata.len() < 16 {
                    return Err(Error::new(format!("apfs: short xattr stream record for {name}")));
                }
                let obj_id = rd_le64(xdata, 0);
                let size = rd_le64(xdata, 8);
                if size > MAX_XATTR_STREAM {
                    return Err(Error::new(format!(
                        "apfs: xattr {name} is too large ({size} bytes; limit {MAX_XATTR_STREAM} bytes)"
                    )));
                }
                let data = self.read_extent_range(vol, obj_id, size, 0, size as usize)?;
                return Ok(Some(data));
            }
            if flags & XATTR_DATA_EMBEDDED != 0 || flags == 0 {
                return Ok(Some(xdata.to_vec()));
            }
            return Ok(Some(xdata.to_vec()));
        }
        Ok(None)
    }

    // --------------------------------------------------------- inode helpers

    fn logical_size(&self, vol: &Volume, inode: &Inode) -> Result<u64> {
        let mut size = inode.ds_size.unwrap_or(0);
        if inode.is_reg() && inode.bsd_flags & APFS_UF_COMPRESSED != 0 {
            if inode.internal_flags & INODE_HAS_UNCOMPRESSED_SIZE != 0 {
                size = inode.uncompressed_size;
            } else if let Some(dec) = self.volume_xattr(vol, inode.ino, DECMPFS_EA)? {
                if dec.len() >= 16 && rd_le32(&dec, 0) == DECMPFS_MAGIC {
                    size = rd_le64(&dec, 8);
                }
            }
        }
        if inode.is_dir() {
            size = 0;
        }
        Ok(size)
    }

    fn entry_from_inode(
        &self,
        vol: &Volume,
        ino: u64,
        inode: &Inode,
        name: &str,
        full_path: &str,
    ) -> Result<UnifiedEntry> {
        let is_dir = inode.is_dir();
        let is_symlink = inode.is_symlink();
        let mut link_target = None;
        if is_symlink {
            let target = self
                .volume_xattr(vol, ino, SYMLINK_EA)?
                .map(|b| String::from_utf8_lossy(trim_nuls(&b)).into_owned())
                .unwrap_or_default();
            link_target = Some(target);
        }
        let size = if is_symlink {
            link_target.as_ref().map(|s| s.len() as u64).unwrap_or(0)
        } else {
            self.logical_size(vol, inode)?
        };
        let nlink = if is_dir {
            None
        } else {
            Some(inode.nlink.max(1) as u32)
        };
        Ok(UnifiedEntry {
            name: name.to_string(),
            path: full_path.to_string(),
            is_dir,
            is_symlink,
            size,
            mode: inode.mode,
            inode: ino as u32,
            inode64: ino,
            mtime: inode.mtime_ns / 1_000_000_000,
            link_target,
            nlink,
        })
    }

    /// Decode directory records of `dir_ino` as `(name, file_id)` pairs.
    /// `file_id` is the full 64-bit inode number stored in the directory
    /// record value; callers must keep it as u64 (never round-trip through
    /// the 32-bit `UnifiedEntry.inode` view).
    fn volume_dir_records(&self, vol: &Volume, dir_ino: u64) -> Result<Vec<(String, u64)>> {
        let trees = self.ready(vol)?;
        let entries = self.scan_catalog(&trees.fs, dir_ino, APFS_TYPE_DIR_REC)?;
        let mut out = Vec::new();
        for (k, v) in entries {
            let name_bytes: &[u8] = if trees.hashed_drec {
                if k.len() < 12 {
                    continue;
                }
                let nlh = rd_le32(&k, 8);
                let nl = (nlh & 0x3ff) as usize;
                if 12 + nl > k.len() {
                    continue;
                }
                &k[12..12 + nl]
            } else {
                if k.len() < 10 {
                    continue;
                }
                let nl = rd_le16(&k, 8) as usize;
                if 10 + nl > k.len() {
                    continue;
                }
                &k[10..10 + nl]
            };
            let name_raw = cstr_bytes(name_bytes);
            if name_raw.is_empty() || name_raw.contains(&b'/') {
                continue;
            }
            let name = String::from_utf8_lossy(name_raw).into_owned();
            if name == "." || name == ".." {
                continue;
            }
            if v.len() < 18 {
                continue;
            }
            out.push((name, rd_le64(&v, 0)));
        }
        Ok(out)
    }

    fn volume_list_dir(&self, vol: &Volume, dir_ino: u64, base_path: &str) -> Result<Vec<UnifiedEntry>> {
        let records = self.volume_dir_records(vol, dir_ino)?;
        let mut out = Vec::new();
        for (name, file_id) in records {
            let inode = match self.volume_inode(vol, file_id)? {
                Some(i) => i,
                None => continue,
            };
            let full_path = if base_path == "/" || base_path.is_empty() {
                format!("/{name}")
            } else {
                format!("{}/{}", base_path.trim_end_matches('/'), name)
            };
            out.push(self.entry_from_inode(vol, file_id, &inode, &name, &full_path)?);
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    /// Canonical lookup key used for hashed APFS directory records: apply
    /// Unicode full case folding when the volume is case-insensitive, then
    /// canonical decomposition (NFD).  This lets an NFC query (`caf\u{e9}`)
    /// match an NFD on-disk name (`cafe\u{301}`) and vice versa.
    fn fold_name(name: &str, case_insensitive: bool) -> String {
        let folded: String = if case_insensitive {
            name.chars().case_fold().collect()
        } else {
            name.to_string()
        };
        folded.nfd().collect()
    }

    /// Walk `comps` below the volume root, returning the raw 64-bit inode
    /// number.
    fn volume_lookup(&self, vol: &Volume, comps: &[&str]) -> Result<u64> {
        let trees = self.ready(vol)?;
        let mut ino = ROOT_DIR_INO_NUM;
        for comp in comps {
            let inode = self
                .volume_inode(vol, ino)?
                .ok_or_else(|| Error::new(format!("apfs: inode {ino} is missing")))?;
            if !inode.is_dir() {
                return Err(Error::new(format!(
                    "apfs: not a directory while resolving '{}'",
                    comp
                )));
            }
            let records = self.volume_dir_records(vol, ino)?;
            let mut found = records
                .iter()
                .find(|(name, _)| name == *comp)
                .map(|(_, file_id)| *file_id);
            if found.is_none() && trees.hashed_drec {
                let want = Self::fold_name(comp, trees.case_insensitive);
                found = records
                    .iter()
                    .find(|(name, _)| {
                        Self::fold_name(name, trees.case_insensitive) == want
                    })
                    .map(|(_, file_id)| *file_id);
            }
            let Some(next) = found else {
                return Err(Error::new(format!(
                    "apfs: no such file or directory: /{}/{}",
                    vol.name,
                    comps.join("/")
                )));
            };
            ino = next;
        }
        Ok(ino)
    }

    // ------------------------------------------------------------- extents

    fn file_extents(&self, vol: &Volume, pid: u64) -> Result<Vec<Extent>> {
        let trees = self.ready(vol)?;
        let mut out = Vec::new();
        if let Some(fext) = &trees.fext {
            for (logical, len, phys) in self.scan_fext_prefix(fext, pid)? {
                out.push(Extent { logical, len, phys });
            }
        } else {
            let entries = self.scan_catalog(&trees.fs, pid, APFS_TYPE_FILE_EXTENT)?;
            for (k, v) in entries {
                if k.len() < 16 || v.len() < 24 {
                    continue;
                }
                if rd_le64(&k, 0) & OBJ_ID_MASK != pid {
                    continue;
                }
                let logical = rd_le64(&k, 8);
                let len = rd_le64(&v, 0) & FILE_EXTENT_LEN_MASK;
                let phys = rd_le64(&v, 8);
                if len != 0 {
                    out.push(Extent { logical, len, phys });
                }
            }
        }
        out.sort_by_key(|e| e.logical);
        Ok(out)
    }

    fn read_extent_range(
        &self,
        vol: &Volume,
        pid: u64,
        logical_size: u64,
        offset: u64,
        length: usize,
    ) -> Result<Vec<u8>> {
        if offset >= logical_size || length == 0 {
            return Ok(Vec::new());
        }
        let want = ((logical_size - offset) as usize).min(length);
        let end = offset + want as u64;
        let extents = self.file_extents(vol, pid)?;
        let bs = self.block_size;
        let mut out = Vec::with_capacity(want);
        let mut pos = offset;
        for ext in &extents {
            if pos >= end {
                break;
            }
            let ext_end = ext.logical.saturating_add(ext.len);
            if ext_end <= pos {
                continue;
            }
            if ext.logical > pos {
                let gap_end = ext.logical.min(end);
                out.resize(out.len() + (gap_end - pos) as usize, 0u8);
                pos = gap_end;
                if pos >= end {
                    break;
                }
            }
            let seg_start = pos.max(ext.logical);
            let seg_end = end.min(ext_end);
            if seg_end <= seg_start {
                continue;
            }
            let n = (seg_end - seg_start) as usize;
            if ext.phys == 0 {
                out.resize(out.len() + n, 0u8);
            } else {
                let byte_in_ext = seg_start - ext.logical;
                let disk_off = ext
                    .phys
                    .checked_mul(bs)
                    .and_then(|v| v.checked_add(byte_in_ext))
                    .ok_or_else(|| Error::new("apfs: file extent offset overflow"))?;
                let phys_block = ext.phys + byte_in_ext / bs;
                let phys_end = ext.phys + (byte_in_ext + (seg_end - seg_start) + bs - 1) / bs;
                if phys_end > self.block_count {
                    return Err(Error::new(format!(
                        "apfs: file extent at block {phys_block} is outside the container"
                    )));
                }
                let chunk = read_vec(&*self.dev, disk_off, n)?;
                out.extend_from_slice(&chunk);
            }
            pos = seg_end;
        }
        if pos < end {
            out.resize(out.len() + (end - pos) as usize, 0u8);
        }
        out.truncate(want);
        Ok(out)
    }

    // ------------------------------------------------------------- decmpfs

    fn decmpfs_read_range(
        &self,
        vol: &Volume,
        ino: u64,
        inode: &Inode,
        offset: u64,
        length: usize,
    ) -> Result<Vec<u8>> {
        let dec = self
            .volume_xattr(vol, ino, DECMPFS_EA)?
            .ok_or_else(|| Error::new("apfs: UF_COMPRESSED is set but com.apple.decmpfs is missing"))?;
        if dec.len() < 16 || rd_le32(&dec, 0) != DECMPFS_MAGIC {
            return Err(Error::new("apfs: invalid com.apple.decmpfs header"));
        }
        let algo = rd_le32(&dec, 4);
        let usize_total = rd_le64(&dec, 8);
        let inline_data = &dec[16..];
        if offset >= usize_total || length == 0 {
            return Ok(Vec::new());
        }
        // Guard against absurd headers claiming terabytes before allocating.
        if usize_total > (1u64 << 40) {
            return Err(Error::new(format!(
                "apfs: decmpfs header claims an implausible size of {usize_total} bytes"
            )));
        }
        let want = (usize_total - offset).min(length as u64) as usize;
        let end = offset + want as u64;
        let in_rsrc = matches!(algo, 4 | 8 | 10 | 12 | 14);
        if !in_rsrc {
            if usize_total > MAX_INLINE_DECMPFS {
                return Err(Error::new(format!(
                    "apfs: inline decmpfs data claims {usize_total} bytes, exceeding the {MAX_INLINE_DECMPFS} byte limit"
                )));
            }
            let whole = self.decmpfs_inline_chunk(algo, inline_data, usize_total as usize)?;
            let s = offset as usize;
            let e = end as usize;
            if whole.len() < e {
                return Err(Error::new("apfs: decmpfs data is shorter than its header size"));
            }
            return Ok(whole[s..e].to_vec());
        }
        let rsrc = self
            .volume_xattr(vol, ino, RSRC_FORK_EA)?
            .ok_or_else(|| Error::new("apfs: decmpfs resource fork is missing"))?;
        let chunks = (usize_total + DECMPFS_CHUNK - 1) / DECMPFS_CHUNK;
        let first = offset / DECMPFS_CHUNK;
        let last = (end - 1) / DECMPFS_CHUNK;
        let mut out = Vec::with_capacity(want);
        for ci in first..=last {
            let expected = (usize_total - ci * DECMPFS_CHUNK).min(DECMPFS_CHUNK) as usize;
            let src = if algo == 4 {
                self.rsrc_chunk_fixed(&rsrc, ci)?
            } else {
                self.rsrc_chunk_abs(&rsrc, ci, chunks)?
            };
            let chunk = self.decmpfs_inline_chunk(algo, src, expected)?;
            let chunk_start = ci * DECMPFS_CHUNK;
            let s = offset.max(chunk_start) - chunk_start;
            let e = end.min(chunk_start + expected as u64) - chunk_start;
            if (e as usize) > chunk.len() {
                return Err(Error::new("apfs: decmpfs chunk is shorter than expected"));
            }
            out.extend_from_slice(&chunk[s as usize..e as usize]);
        }
        let _ = inode;
        Ok(out)
    }

    fn rsrc_chunk_fixed<'a>(&self, rsrc: &'a [u8], ci: u64) -> Result<&'a [u8]> {
        if rsrc.len() < 16 {
            return Err(Error::new("apfs: short decmpfs resource fork"));
        }
        let data_off = rd_be32(rsrc, 0) as usize;
        let base = data_off
            .checked_add(4)
            .ok_or_else(|| Error::new("apfs: bad resource fork header"))?;
        if base + 4 > rsrc.len() {
            return Err(Error::new("apfs: bad resource fork data offset"));
        }
        let count = rd_le32(rsrc, base) as u64;
        if ci >= count {
            return Err(Error::new("apfs: decmpfs chunk index out of range"));
        }
        let ent = base + 4 + (ci as usize) * 8;
        if ent + 8 > rsrc.len() {
            return Err(Error::new("apfs: decmpfs chunk table out of range"));
        }
        let off = rd_le32(rsrc, ent) as usize;
        let len = rd_le32(rsrc, ent + 4) as usize;
        let s = base
            .checked_add(off)
            .ok_or_else(|| Error::new("apfs: decmpfs chunk offset overflow"))?;
        let e = s.checked_add(len).ok_or_else(|| Error::new("apfs: decmpfs chunk overflow"))?;
        if e > rsrc.len() {
            return Err(Error::new("apfs: decmpfs chunk out of range"));
        }
        Ok(&rsrc[s..e])
    }

    fn rsrc_chunk_abs<'a>(&self, rsrc: &'a [u8], ci: u64, chunks: u64) -> Result<&'a [u8]> {
        let need = ((chunks + 1) as usize)
            .checked_mul(4)
            .ok_or_else(|| Error::new("apfs: decmpfs chunk table overflow"))?;
        if rsrc.len() < need {
            return Err(Error::new("apfs: decmpfs resource fork chunk table is truncated"));
        }
        let off0 = rd_le32(rsrc, (ci * 4) as usize) as usize;
        let off1 = rd_le32(rsrc, ((ci + 1) * 4) as usize) as usize;
        if off1 < off0 || off1 > rsrc.len() {
            return Err(Error::new("apfs: bad decmpfs chunk offsets"));
        }
        Ok(&rsrc[off0..off1])
    }

    fn decmpfs_inline_chunk(&self, algo: u32, src: &[u8], expected: usize) -> Result<Vec<u8>> {
        if expected == 0 {
            return Ok(Vec::new());
        }
        if expected > MAX_DECMPFS_EXPECTED {
            return Err(Error::new(format!(
                "apfs: decmpfs chunk would expand to {expected} bytes, exceeding the {MAX_DECMPFS_EXPECTED} byte limit"
            )));
        }
        if src.is_empty() {
            return Err(Error::new("apfs: empty decmpfs payload"));
        }
        let raw = |src: &[u8], marker: u8, expected: usize| -> Option<Vec<u8>> {
            if src[0] == marker && src.len() == expected + 1 {
                Some(src[1..].to_vec())
            } else if src.len() == expected {
                Some(src.to_vec())
            } else {
                None
            }
        };
        match algo {
            1 => {
                if src.len() < expected {
                    return Err(Error::new("apfs: decmpfs inline data is truncated"));
                }
                Ok(src[..expected].to_vec())
            }
            3 | 4 => {
                if src[0] == 0x78 {
                    zlib_decompress(src, expected)
                } else if let Some(v) = raw(src, 0xff, expected) {
                    Ok(v)
                } else {
                    Err(Error::new(format!("apfs: bad zlib decmpfs payload ({} bytes)", src.len())))
                }
            }
            7 | 8 => {
                if let Some(v) = raw(src, 0x06, expected) {
                    return Ok(v);
                }
                let mut out = vec![0u8; expected];
                let n = ferrosys_lzfse::decompress_lzvn(src, &mut out)
                    .map_err(|e| Error::new(format!("apfs: LZVN decmpfs stream is corrupt: {e}")))?;
                if n != expected {
                    return Err(Error::new(format!(
                        "apfs: LZVN decmpfs stream expanded to {n} bytes, expected {expected}"
                    )));
                }
                Ok(out)
            }
            9 | 10 => {
                if let Some(v) = raw(src, 0xcc, expected) {
                    return Ok(v);
                }
                if src.len() == expected {
                    return Ok(src.to_vec());
                }
                Err(Error::new("apfs: bad uncompressed decmpfs payload"))
            }
            11 | 12 => {
                if let Some(v) = raw(src, 0xff, expected) {
                    return Ok(v);
                }
                let mut out = vec![0u8; expected];
                let n = ferrosys_lzfse::decompress_lzfse(src, &mut out)
                    .map_err(|e| Error::new(format!("apfs: LZFSE decmpfs stream is corrupt: {e}")))?;
                if n != expected {
                    return Err(Error::new(format!(
                        "apfs: LZFSE decmpfs stream expanded to {n} bytes, expected {expected}"
                    )));
                }
                Ok(out)
            }
            13 | 14 => {
                if let Some(v) = raw(src, 0xff, expected) {
                    return Ok(v);
                }
                let mut out = Vec::with_capacity(expected);
                let n = zbitmap::decompress(src, &mut out, expected)
                    .map_err(|e| Error::new(format!("apfs: LZBITMAP decmpfs stream is corrupt: {e}")))?;
                if n != expected || out.len() != expected {
                    return Err(Error::new(format!(
                        "apfs: LZBITMAP decmpfs stream expanded to {n} bytes, expected {expected}"
                    )));
                }
                Ok(out)
            }
            0x8000_0001 | 0x8000_0002 => {
                Err(Error::new("apfs: dataless file (content is not stored locally)"))
            }
            other => Err(Error::new(format!(
                "apfs: unsupported decmpfs compression type {other:#x}"
            ))),
        }
    }

    // ------------------------------------------------------- path handling

    fn split_path(path: &str) -> Vec<&str> {
        path.split('/').filter(|c| !c.is_empty()).collect()
    }

    fn root_entry() -> UnifiedEntry {
        UnifiedEntry {
            name: String::new(),
            path: "/".to_string(),
            is_dir: true,
            is_symlink: false,
            size: 0,
            mode: MODE_S_IFDIR | 0o755,
            inode: 0,
            inode64: 0,
            mtime: 0,
            link_target: None,
            nlink: None,
        }
    }

    fn volume_entry(vol: &Volume) -> UnifiedEntry {
        UnifiedEntry {
            name: vol.name.clone(),
            path: format!("/{}", vol.name),
            is_dir: true,
            is_symlink: false,
            size: 0,
            mode: MODE_S_IFDIR | 0o755,
            inode: vol.index as u32,
            inode64: vol.index as u64,
            mtime: 0,
            link_target: None,
            nlink: None,
        }
    }

    fn find_volume(&self, name: &str) -> Result<&Volume> {
        self.volumes
            .iter()
            .find(|v| v.name == name)
            .ok_or_else(|| {
                let names: Vec<&str> = self.volumes.iter().map(|v| v.name.as_str()).collect();
                Error::new(format!(
                    "apfs: no such volume '{name}' (available: {})",
                    names.join(", ")
                ))
            })
    }

    fn full_path(vol: &Volume, comps: &[&str]) -> String {
        let mut s = format!("/{}", vol.name);
        for c in comps {
            s.push('/');
            s.push_str(c);
        }
        s
    }

    pub fn kind(&self) -> &'static str {
        "apfs"
    }

    pub fn info(&self) -> Vec<(String, String)> {
        let mut out = vec![
            ("block_size".to_string(), self.block_size.to_string()),
            ("block_count".to_string(), self.block_count.to_string()),
            ("xid".to_string(), self.xid.to_string()),
            ("container_uuid".to_string(), hex(&self.uuid)),
            ("volume_count".to_string(), self.volumes.len().to_string()),
        ];
        for v in &self.volumes {
            let mut desc = format!(
                "name={} role={:#06x} uuid={} sealed={} encrypted={}",
                v.name,
                v.role,
                hex(&v.uuid),
                if v.sealed { "yes" } else { "no" },
                if v.encrypted { "yes" } else { "no" }
            );
            if let VolState::Unavailable(e) = &v.state {
                desc.push_str(&format!(" error=\"{e}\""));
            }
            out.push((format!("volume_{}", v.index), desc));
        }
        out
    }

    pub fn list(&self, path: &str) -> Result<Vec<UnifiedEntry>> {
        let comps = Self::split_path(path);
        if comps.is_empty() {
            let mut v: Vec<UnifiedEntry> = self.volumes.iter().map(Self::volume_entry).collect();
            v.sort_by(|a, b| a.name.cmp(&b.name));
            return Ok(v);
        }
        let vol = self.find_volume(comps[0])?;
        if comps.len() == 1 {
            if vol.encrypted || matches!(vol.state, VolState::Unavailable(_)) {
                return Err(Error::new(match &vol.state {
                    VolState::Unavailable(m) => m.clone(),
                    _ => format!("apfs: volume '{}' is unavailable", vol.name),
                }));
            }
            let base = format!("/{}", vol.name);
            return self.volume_list_dir(vol, ROOT_DIR_INO_NUM, &base);
        }
        let rel = &comps[1..];
        let ino = self.volume_lookup(vol, rel)?;
        let inode = self
            .volume_inode(vol, ino)?
            .ok_or_else(|| Error::new("apfs: inode is missing"))?;
        if !inode.is_dir() {
            return Err(Error::new(format!("apfs: {path}: not a directory")));
        }
        self.volume_list_dir(vol, ino, &Self::full_path(vol, rel))
    }

    pub fn stat_entry(&self, path: &str) -> Result<UnifiedEntry> {
        let comps = Self::split_path(path);
        if comps.is_empty() {
            return Ok(Self::root_entry());
        }
        let vol = self.find_volume(comps[0])?;
        if comps.len() == 1 {
            return Ok(Self::volume_entry(vol));
        }
        let rel = &comps[1..];
        let ino = self.volume_lookup(vol, rel)?;
        let inode = self
            .volume_inode(vol, ino)?
            .ok_or_else(|| Error::new("apfs: inode is missing"))?;
        let fp = Self::full_path(vol, rel);
        let name = rel.last().copied().unwrap_or("");
        self.entry_from_inode(vol, ino, &inode, name, &fp)
    }

    pub fn read_range(&self, path: &str, offset: u64, length: usize) -> Result<Vec<u8>> {
        let comps = Self::split_path(path);
        if comps.len() < 2 {
            return Err(Error::new(format!("apfs: {path}: is a directory")));
        }
        let vol = self.find_volume(comps[0])?;
        let rel = &comps[1..];
        let ino = self.volume_lookup(vol, rel)?;
        let inode = self
            .volume_inode(vol, ino)?
            .ok_or_else(|| Error::new("apfs: inode is missing"))?;
        if inode.is_dir() {
            return Err(Error::new(format!("apfs: {path}: is a directory")));
        }
        if inode.is_symlink() {
            let target = self
                .volume_xattr(vol, ino, SYMLINK_EA)?
                .map(|b| trim_nuls(&b).to_vec())
                .unwrap_or_default();
            return Ok(slice_range(&target, offset, length));
        }
        if !inode.is_reg() {
            return Err(Error::new(format!("apfs: {path}: not a regular file")));
        }
        let size = self.logical_size(vol, &inode)?;
        if inode.bsd_flags & APFS_UF_COMPRESSED != 0 {
            return self.decmpfs_read_range(vol, ino, &inode, offset, length);
        }
        self.read_extent_range(vol, inode.private_id, size, offset, length)
    }

    pub fn read_file(&self, path: &str) -> Result<Vec<u8>> {
        let st = self.stat_entry(path)?;
        if st.is_dir {
            return Err(Error::new(format!("apfs: {path}: is a directory")));
        }
        if st.size > MAX_READ_FILE {
            return Err(Error::new(
                "apfs: file is larger than 1 GiB; use read_range() instead of read_file()",
            ));
        }
        self.read_range(path, 0, st.size as usize)
    }

    pub fn list_xattr(&self, path: &str) -> Result<Vec<String>> {
        let comps = Self::split_path(path);
        if comps.len() < 2 {
            return Err(Error::new(format!("apfs: {path}: is a directory")));
        }
        let vol = self.find_volume(comps[0])?;
        let ino = self.volume_lookup(vol, &comps[1..])?;
        self.xattr_names(vol, ino)
    }

    pub fn get_xattr(&self, path: &str, name: &str) -> Result<Vec<u8>> {
        let comps = Self::split_path(path);
        if comps.len() < 2 {
            return Err(Error::new(format!("apfs: {path}: is a directory")));
        }
        let vol = self.find_volume(comps[0])?;
        let ino = self.volume_lookup(vol, &comps[1..])?;
        self.volume_xattr(vol, ino, name)?
            .ok_or_else(|| Error::new(format!("apfs: {path}: no such extended attribute: {name}")))
    }
}

fn slice_range(data: &[u8], offset: u64, length: usize) -> Vec<u8> {
    if offset >= data.len() as u64 || length == 0 {
        return Vec::new();
    }
    let s = offset as usize;
    let e = (s + length).min(data.len());
    data[s..e].to_vec()
}
