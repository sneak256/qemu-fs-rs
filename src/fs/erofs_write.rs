// SPDX-License-Identifier: GPL-2.0-or-later
//! In-place writer for EROFS images.
//!
//! EROFS is designed as a read-only filesystem, so each mutation materialises
//! the complete tree, applies the change and writes a fresh uncompressed
//! EROFS image (flat plain layouts, 64-byte extended inodes).  This keeps the
//! on-disk format simple and compatible with the Linux EROFS reader while
//! providing the same file-operation surface as the ext4/NTFS writers.

use super::erofs::{Erofs, ErofsEntry};
use crate::fs::mkfs::FormatOptions;
use crate::io::*;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

const S_IFMT: u16 = 0o170000;
const S_IFDIR: u16 = 0o040000;
const S_IFREG: u16 = 0o100000;
const S_IFLNK: u16 = 0o120000;
const EROFS_MAGIC: u32 = 0xE0F5_E1E2;
const SUPER_OFFSET: u64 = 1024;
const META_START: u64 = 1152; // 32-byte aligned, immediately after the superblock
const ROOT_NID: u64 = META_START / 32;
const NULL_ADDR: u32 = 0xFFFF_FFFF;
const FT_REG: u8 = 1;
const FT_DIR: u8 = 2;
const FT_SYMLINK: u8 = 7;
const FEATURE_COMPAT_MTIME: u32 = 0x2;

#[derive(Clone, Debug)]
enum Kind {
    Dir,
    File,
    Symlink,
}

#[derive(Clone, Debug)]
struct Node {
    #[allow(dead_code)]
    name: String,
    kind: Kind,
    mode: u16,
    mtime: u64,
    uid: u32,
    gid: u32,
    mtime_nsec: u32,
    data: Vec<u8>,
    children: BTreeMap<String, Node>,
}

impl Node {
    fn dir(name: &str, mtime: u64) -> Node {
        Node {
            name: name.to_string(),
            kind: Kind::Dir,
            mode: S_IFDIR | 0o755,
            mtime,
            uid: 0,
            gid: 0,
            mtime_nsec: 0,
            data: Vec::new(),
            children: BTreeMap::new(),
        }
    }
    fn is_dir(&self) -> bool {
        matches!(self.kind, Kind::Dir)
    }
    fn file_type(&self) -> u8 {
        match self.kind {
            Kind::Dir => FT_DIR,
            Kind::File => FT_REG,
            Kind::Symlink => FT_SYMLINK,
        }
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn split_path(path: &str) -> Result<Vec<&str>> {
    let mut out = Vec::new();
    for c in path.split('/') {
        if c.is_empty() || c == "." {
            continue;
        }
        if c == ".." {
            return Err(Error::new(format!("erofs: '..' is not allowed in path {path}")));
        }
        if c.as_bytes().contains(&0) {
            return Err(Error::new("erofs: file name contains NUL"));
        }
        out.push(c);
    }
    if out.iter().any(|c| c.len() > 255) {
        return Err(Error::new("erofs: file name is longer than 255 bytes"));
    }
    Ok(out)
}

fn load_node(fs: &Erofs, path: &str, st: &ErofsEntry) -> Result<Node> {
    if fs.nid_has_xattr(st.nid)? {
        return Err(Error::new(format!(
            "erofs: {path} has extended attributes; rebuilding an image with xattrs is not supported"
        )));
    }
    let typ = st.mode & S_IFMT;
    let kind = match typ {
        S_IFDIR => Kind::Dir,
        S_IFREG => Kind::File,
        S_IFLNK => Kind::Symlink,
        _ => {
            return Err(Error::new(format!(
                "erofs: {path} has unsupported inode type {typ:#o}"
            )))
        }
    };
    let mut node = Node {
        name: st.name.clone(),
        kind: kind.clone(),
        mode: st.mode,
        mtime: st.mtime,
        uid: st.uid,
        gid: st.gid,
        mtime_nsec: st.mtime_nsec,
        data: Vec::new(),
        children: BTreeMap::new(),
    };
    if matches!(kind, Kind::Dir) {
        let mut children = fs.list(path)?;
        children.sort_by(|a, b| a.name.cmp(&b.name));
        for e in children {
            let child_path = e.path.clone();
            let child = load_node(fs, &child_path, &e)?;
            node.children.insert(e.name.clone(), child);
        }
    } else {
        node.data = fs.read_file(path)?;
    }
    Ok(node)
}

fn load_tree(fs: &Erofs) -> Result<Node> {
    let st = fs.stat("/")?;
    load_node(fs, "/", &st)
}

fn get_dir_mut<'a>(root: &'a mut Node, comps: &[&str]) -> Result<&'a mut Node> {
    let mut cur = root;
    for comp in comps {
        let next = cur
            .children
            .get_mut(*comp)
            .ok_or_else(|| Error::new(format!("erofs: not found: {}", comps.join("/"))))?;
        if !next.is_dir() {
            return Err(Error::new(format!(
                "erofs: {} is not a directory",
                comps.join("/")
            )));
        }
        cur = next;
    }
    Ok(cur)
}

fn split_parent(path: &str) -> Result<(Vec<&str>, String)> {
    let mut comps = split_path(path)?;
    let name = comps
        .pop()
        .ok_or_else(|| Error::new(format!("erofs: cannot operate on the root directory: {path}")))?
        .to_string();
    Ok((comps, name))
}

fn new_file_mode(mode: Option<u16>, existing: Option<u16>) -> u16 {
    let bits = mode
        .or_else(|| existing.map(|m| m & 0o7777))
        .unwrap_or(0o644);
    S_IFREG | (bits & 0o7777)
}

impl Erofs {
    pub fn is_writable(&self) -> bool {
        self.dev.writable()
    }

    fn mutate<F>(&self, op: F) -> Result<()>
    where
        F: FnOnce(&mut Node) -> Result<()>,
    {
        if !self.dev.writable() {
            return Err(Error::new("erofs: filesystem is read-only"));
        }
        let mut root = load_tree(self)?;
        op(&mut root)?;
        self.write_tree(&root)
    }

    pub fn create_file_with(
        &self,
        path: &str,
        data: &[u8],
        mode: Option<u16>,
        mtime: Option<u32>,
    ) -> Result<()> {
        let (parents, name) = split_parent(path)?;
        self.mutate(|root| {
            let dir = get_dir_mut(root, &parents)?;
            if dir.children.get(&name).map_or(false, |n| n.is_dir()) {
                return Err(Error::new(format!("erofs: {path} is a directory")));
            }
            let existing = dir.children.get(&name).map(|n| (n.mode, n.uid, n.gid));
            let existing_mode = existing.map(|(m, _, _)| m);
            let node = Node {
                name: name.clone(),
                kind: Kind::File,
                mode: new_file_mode(mode, existing_mode),
                mtime: mtime.map(|m| m as u64).unwrap_or_else(now_secs),
                uid: existing.map(|(_, u, _)| u).unwrap_or(0),
                gid: existing.map(|(_, _, g)| g).unwrap_or(0),
                mtime_nsec: 0,
                data: data.to_vec(),
                children: BTreeMap::new(),
            };
            dir.children.insert(name.clone(), node);
            Ok(())
        })
    }

    pub fn mkdir_with(&self, path: &str, mode: Option<u16>, mtime: Option<u32>) -> Result<()> {
        let (parents, name) = split_parent(path)?;
        self.mutate(|root| {
            let dir = get_dir_mut(root, &parents)?;
            if dir.children.contains_key(&name) {
                return Err(Error::new(format!("erofs: {path}: already exists")));
            }
            let mut node = Node::dir(&name, mtime.map(|m| m as u64).unwrap_or_else(now_secs));
            if let Some(m) = mode {
                node.mode = S_IFDIR | (m & 0o7777);
            }
            dir.children.insert(name.clone(), node);
            Ok(())
        })
    }

    pub fn remove(&self, path: &str) -> Result<()> {
        let (parents, name) = split_parent(path)?;
        self.mutate(|root| {
            let dir = get_dir_mut(root, &parents)?;
            let node = dir
                .children
                .get(&name)
                .ok_or_else(|| Error::new(format!("erofs: not found: {path}")))?;
            if node.is_dir() && !node.children.is_empty() {
                return Err(Error::new(format!(
                    "erofs: {path}: directory not empty"
                )));
            }
            dir.children.remove(&name);
            Ok(())
        })
    }

    pub fn rename(&self, src: &str, dst: &str) -> Result<()> {
        let (sparents, sname) = split_parent(src)?;
        let (dparents, dname) = split_parent(dst)?;
        if sparents == dparents && sname == dname {
            return Ok(());
        }
        if dparents.len() >= sparents.len()
            && dparents[..sparents.len()] == sparents[..]
            && dparents.get(sparents.len()).map(|s| *s == sname).unwrap_or(false)
        {
            return Err(Error::new(format!(
                "erofs: cannot move {src} into its own subtree"
            )));
        }
        self.mutate(|root| {
            let src_is_dir = {
                let sdir = get_dir_mut(root, &sparents)?;
                sdir.children
                    .get(&sname)
                    .ok_or_else(|| Error::new(format!("erofs: not found: {src}")))?
                    .is_dir()
            };
            {
                let ddir = get_dir_mut(root, &dparents)?;
                if let Some(existing) = ddir.children.get(&dname) {
                    if existing.is_dir() {
                        if !src_is_dir {
                            return Err(Error::new(format!("erofs: {dst}: is a directory")));
                        }
                        if !existing.children.is_empty() {
                            return Err(Error::new(format!(
                                "erofs: {dst}: directory not empty"
                            )));
                        }
                    } else if src_is_dir {
                        return Err(Error::new(format!("erofs: {dst}: not a directory")));
                    }
                }
            }
            let node = {
                let sdir = get_dir_mut(root, &sparents)?;
                sdir.children.remove(&sname).unwrap()
            };
            let ddir = get_dir_mut(root, &dparents)?;
            ddir.children.insert(dname.clone(), node);
            Ok(())
        })
    }

    pub fn set_meta(&self, path: &str, mode: Option<u16>, mtime: Option<u32>) -> Result<()> {
        let comps = split_path(path)?;
        self.mutate(|root| {
            let node = if comps.is_empty() {
                root
            } else {
                let (parents, name) = comps.split_at(comps.len() - 1);
                get_dir_mut(root, parents)?
                    .children
                    .get_mut(name[0])
                    .ok_or_else(|| Error::new(format!("erofs: not found: {path}")))?
            };
            if let Some(m) = mode {
                node.mode = (node.mode & S_IFMT) | (m & 0o7777);
            }
            if let Some(mt) = mtime {
                node.mtime = mt as u64;
            }
            Ok(())
        })
    }

    pub fn symlink_with(
        &self,
        path: &str,
        target: &str,
        mode: Option<u16>,
        mtime: Option<u32>,
    ) -> Result<()> {
        let (parents, name) = split_parent(path)?;
        self.mutate(|root| {
            let dir = get_dir_mut(root, &parents)?;
            if dir.children.get(&name).map_or(false, |n| n.is_dir()) {
                return Err(Error::new(format!("erofs: {path} is a directory")));
            }
            let bits = mode.unwrap_or(0o777) & 0o7777;
            let node = Node {
                name: name.clone(),
                kind: Kind::Symlink,
                mode: S_IFLNK | bits,
                mtime: mtime.map(|m| m as u64).unwrap_or_else(now_secs),
                uid: 0,
                gid: 0,
                mtime_nsec: 0,
                data: target.as_bytes().to_vec(),
                children: BTreeMap::new(),
            };
            dir.children.insert(name.clone(), node);
            Ok(())
        })
    }

    pub fn truncate(&self, path: &str, size: u64) -> Result<()> {
        let comps = split_path(path)?;
        let new_len = usize::try_from(size)
            .map_err(|_| Error::new(format!("erofs: {path}: size {size} is too large")))?;
        self.mutate(|root| {
            if comps.is_empty() {
                return Err(Error::new("erofs: cannot truncate the root directory"));
            }
            let (parents, name) = comps.split_at(comps.len() - 1);
            let node = get_dir_mut(root, parents)?
                .children
                .get_mut(name[0])
                .ok_or_else(|| Error::new(format!("erofs: not found: {path}")))?;
            if !matches!(node.kind, Kind::File) {
                return Err(Error::new(format!("erofs: {path} is not a regular file")));
            }
            if new_len < node.data.len() {
                node.data.truncate(new_len);
            } else if new_len > node.data.len() {
                node.data
                    .try_reserve(new_len - node.data.len())
                    .map_err(|_| Error::new(format!("erofs: {path}: out of memory")))?;
                node.data.resize(new_len, 0);
            }
            node.mtime = now_secs();
            Ok(())
        })
    }

    fn write_tree(&self, root: &Node) -> Result<()> {
        let bs = self.block_size as u64;
        if bs != 4096 {
            return Err(Error::new(format!(
                "erofs: writing images with block size {bs} is unsupported (only 4096-byte blocks can be written)"
            )));
        }
        let buf = encode_erofs(root, bs, self, None)?;
        let needed = buf.len() as u64;
        if needed > self.dev.size() {
            self.dev.ensure_len(needed)?;
        }
        self.dev.write_at(&buf, 0)?;
        // Scrub deleted file data left beyond the new image extent; fixed-size
        // containers cannot be truncated safely.
        let final_size = self.dev.size().max(needed);
        if final_size > needed {
            zero_range(self.dev.as_ref(), needed, final_size)?;
        }
        // Refresh cached superblock fields exposed through info().
        let sb = &buf[SUPER_OFFSET as usize..SUPER_OFFSET as usize + 128];
        self.blocks.store(rd_le32(sb, 0x24), Ordering::Relaxed);
        self.meta_blkaddr.store(rd_le32(sb, 0x28), Ordering::Relaxed);
        self.root_nid.store(rd_le16(sb, 0x0e) as u64, Ordering::Relaxed);
        self.build_time.store(rd_le64(sb, 0x18), Ordering::Relaxed);
        self.build_time_nsec.store(rd_le32(sb, 0x20), Ordering::Relaxed);
        self.feature_incompat.store(0, Ordering::Relaxed);
        self.feature_compat.store(FEATURE_COMPAT_MTIME, Ordering::Relaxed);
        self.zero_padding.store(false, Ordering::Relaxed);
        Ok(())
    }
}

struct Flat<'a> {
    node: &'a Node,
    parent: usize,
    nid: u64,
    blkaddr: u32,
    nblocks: u32,
}

fn flatten<'a>(node: &'a Node, parent: usize, out: &mut Vec<Flat<'a>>) -> usize {
    let idx = out.len();
    let nid = ROOT_NID + (idx as u64) * 2; // 64-byte extended inodes, nid unit is 32 bytes
    out.push(Flat {
        node,
        parent: if idx == 0 { 0 } else { parent },
        nid,
        blkaddr: NULL_ADDR,
        nblocks: 0,
    });
    if matches!(node.kind, Kind::Dir) {
        for child in node.children.values() {
            flatten(child, idx, out);
        }
    }
    idx
}

fn dir_entries<'a>(cur: &Flat<'a>, flats: &[Flat<'a>]) -> Vec<(u64, &'a str, u8)> {
    let mut entries: Vec<(u64, &str, u8)> = Vec::new();
    entries.push((cur.nid, ".", FT_DIR));
    entries.push((flats[cur.parent].nid, "..", FT_DIR));
    // Collect by name from the directory node and find their nids in the
    // flat table.
    for (name, child) in &cur.node.children {
        let child_flat = flats
            .iter()
            .find(|f| std::ptr::eq(f.node, child))
            .expect("flat child node");
        entries.push((child_flat.nid, name.as_str(), child.file_type()));
    }
    // Sort names bytewise so binary lookup works on created images.
    entries[2..].sort_by(|a, b| a.1.as_bytes().cmp(b.1.as_bytes()));
    entries
}

fn dir_blocks(cur: &Flat<'_>, flats: &[Flat<'_>], bs: usize) -> Result<Vec<Vec<u8>>> {
    let entries = dir_entries(cur, flats);
    let mut groups: Vec<Vec<(u64, &str, u8)>> = Vec::new();
    let mut cur_group: Vec<(u64, &str, u8)> = Vec::new();
    let mut names_len = 0usize;
    for e in entries {
        if !cur_group.is_empty() && 12 * (cur_group.len() + 1) + names_len + e.1.len() > bs {
            groups.push(std::mem::take(&mut cur_group));
            names_len = 0;
        }
        if 12 * (cur_group.len() + 1) + names_len + e.1.len() > bs {
            return Err(Error::new("erofs: directory entry too large for block size"));
        }
        cur_group.push(e);
        names_len += e.1.len();
    }
    if !cur_group.is_empty() {
        groups.push(cur_group);
    }
    if groups.is_empty() {
        groups.push(Vec::new());
    }
    let mut out = Vec::with_capacity(groups.len());
    for group in groups {
        let mut blk = vec![0u8; bs];
        let nameoff = group.len() * 12;
        let mut pos = nameoff;
        for (i, (nid, name, ft)) in group.iter().enumerate() {
            wr_le64(&mut blk, i * 12, *nid);
            wr_le16(&mut blk, i * 12 + 8, pos as u16);
            blk[i * 12 + 10] = *ft;
            blk[i * 12 + 11] = 0;
            blk[pos..pos + name.len()].copy_from_slice(name.as_bytes());
            pos += name.len();
        }
        out.push(blk);
    }
    Ok(out)
}

fn wr_le16(b: &mut [u8], off: usize, v: u16) {
    b[off..off + 2].copy_from_slice(&v.to_le_bytes());
}
fn wr_le32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
}
fn wr_le64(b: &mut [u8], off: usize, v: u64) {
    b[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

/// Encode a complete uncompressed EROFS image.  `fs` supplies uuid, label and
/// existing superblock/build-time defaults; `None` creates a fresh filesystem.
fn encode_erofs(
    root: &Node,
    bs: u64,
    fs: &Erofs,
    opts: Option<&FormatOptions>,
) -> Result<Vec<u8>> {
    let bs_usize = usize::try_from(bs).map_err(|_| Error::new("erofs: bad block size"))?;
    let mut flats: Vec<Flat> = Vec::new();
    flatten(root, 0, &mut flats);
    if flats.len() > (u16::MAX as usize - ROOT_NID as usize) / 2 {
        return Err(Error::new("erofs: too many inodes"));
    }
    let meta_end = META_START + (flats.len() as u64) * 64;
    let mut cursor = meta_end.div_ceil(bs) as u32;
    let mut dir_cache: Vec<Option<Vec<Vec<u8>>>> = vec![None; flats.len()];
    for i in 0..flats.len() {
        if matches!(flats[i].node.kind, Kind::Dir) {
            let blocks = dir_blocks(&flats[i], &flats, bs_usize)?;
            let nb = blocks.len() as u32;
            flats[i].nblocks = nb;
            flats[i].blkaddr = cursor;
            cursor = cursor
                .checked_add(nb)
                .ok_or_else(|| Error::new("erofs: image is too large"))?;
            dir_cache[i] = Some(blocks);
        } else {
            let n = flats[i].node.data.len();
            if n > 0 {
                let nb = n.div_ceil(bs_usize) as u32;
                flats[i].nblocks = nb;
                flats[i].blkaddr = cursor;
                cursor = cursor
                    .checked_add(nb)
                    .ok_or_else(|| Error::new("erofs: image is too large"))?;
            }
        }
    }
    let needed_blocks = cursor.max(meta_end.div_ceil(bs) as u32);
    let total_blocks = ((fs.dev.size() / bs) as u32).max(needed_blocks);
    let mut buf = vec![0u8; needed_blocks as usize * bs_usize];
    // Superblock.
    let sb = &mut buf[SUPER_OFFSET as usize..SUPER_OFFSET as usize + 128];
    wr_le32(sb, 0x00, EROFS_MAGIC);
    wr_le32(sb, 0x04, 0);
    wr_le32(sb, 0x08, FEATURE_COMPAT_MTIME); // per-inode mtime is present
    sb[0x0c] = bs.trailing_zeros() as u8;
    sb[0x0d] = 0;
    wr_le16(sb, 0x0e, ROOT_NID as u16);
    wr_le64(sb, 0x10, flats.len() as u64);
    wr_le64(sb, 0x18, fs.build_time.load(Ordering::Relaxed).max(0));
    wr_le32(sb, 0x20, fs.build_time_nsec.load(Ordering::Relaxed));
    wr_le32(sb, 0x24, total_blocks);
    wr_le32(sb, 0x28, 0); // meta_blkaddr
    wr_le32(sb, 0x2c, 0); // xattr_blkaddr
    let uuid = opts.and_then(|o| o.uuid).unwrap_or(fs.uuid);
    sb[0x30..0x40].copy_from_slice(&uuid);
    let label = opts
        .map(|o| o.label.as_bytes())
        .unwrap_or(fs.volume_name.as_bytes());
    let mut label_buf = [0u8; 16];
    let n = label.len().min(15);
    label_buf[..n].copy_from_slice(&label[..n]);
    sb[0x40..0x50].copy_from_slice(&label_buf);
    wr_le32(sb, 0x50, 0); // feature_incompat: flat plain only
    // Inodes.
    for (i, f) in flats.iter().enumerate() {
        let off = (META_START as usize) + i * 64;
        let ino = &mut buf[off..off + 64];
        wr_le16(ino, 0x00, 0x1); // version 1 (extended), layout 0 (flat plain)
        wr_le16(ino, 0x02, 0); // xattr_icount
        wr_le16(ino, 0x04, f.node.mode);
        wr_le16(ino, 0x06, 0);
        let size = if matches!(f.node.kind, Kind::Dir) {
            (f.nblocks as u64) * bs
        } else {
            f.node.data.len() as u64
        };
        wr_le64(ino, 0x08, size);
        wr_le32(ino, 0x10, f.blkaddr);
        wr_le32(ino, 0x14, f.nid as u32);
        wr_le32(ino, 0x18, f.node.uid);
        wr_le32(ino, 0x1c, f.node.gid);
        wr_le64(ino, 0x20, f.node.mtime);
        wr_le32(ino, 0x28, f.node.mtime_nsec);
        let nlink = if matches!(f.node.kind, Kind::Dir) {
            2 + f.node.children.values().filter(|c| c.is_dir()).count() as u32
        } else {
            1
        };
        wr_le32(ino, 0x2c, nlink);
    }
    // Directory blocks.
    for (i, f) in flats.iter().enumerate() {
        if let Some(blocks) = &dir_cache[i] {
            for (bi, blk) in blocks.iter().enumerate() {
                let off = (f.blkaddr as usize + bi) * bs_usize;
                buf[off..off + bs_usize].copy_from_slice(blk);
            }
        } else if !f.node.data.is_empty() {
            let off = f.blkaddr as usize * bs_usize;
            let n = f.node.data.len();
            buf[off..off + n].copy_from_slice(&f.node.data);
        }
    }
    Ok(buf)
}

pub(crate) fn format_erofs(dev: &dyn BlockDevice, opts: &FormatOptions) -> Result<()> {
    if !dev.writable() {
        return Err(Error::new("mkfs: image is read-only; open with writable=True"));
    }
    if opts.block_size != 0 && opts.block_size != 4096 {
        return Err(Error::new(format!(
            "mkfs: EROFS write support requires 4096-byte blocks (got {})",
            opts.block_size
        )));
    }
    let bs = 4096u64;
    if dev.size() < 2048 || dev.size() < bs {
        return Err(Error::new("mkfs: image is too small for an EROFS filesystem"));
    }
    let now = now_secs();
    let root = Node::dir("", now);
    let uuid = opts.uuid.unwrap_or_else(|| {
        let mut out = [0u8; 16];
        let x = now ^ ((std::process::id() as u64).rotate_left(17));
        for (i, b) in out.iter_mut().enumerate() {
            *b = (x.rotate_left((i * 13) as u32) >> 24) as u8;
        }
        out[6] = (out[6] & 0x0f) | 0x40;
        out[8] = (out[8] & 0x3f) | 0x80;
        out
    });
    // Build using a temporary Erofs view would require a parsed superblock;
    // encode with a tiny synthetic wrapper instead.
    let tmp = Erofs {
        dev: Arc::new(MemDevice::new(Vec::new())),
        block_size: bs as u32,
        blocks: std::sync::atomic::AtomicU32::new(0),
        meta_blkaddr: std::sync::atomic::AtomicU32::new(0),
        root_nid: std::sync::atomic::AtomicU64::new(ROOT_NID),
        build_time: std::sync::atomic::AtomicU64::new(now),
        build_time_nsec: std::sync::atomic::AtomicU32::new(0),
        volume_name: opts.label.clone(),
        uuid,
        feature_incompat: std::sync::atomic::AtomicU32::new(0),
        feature_compat: std::sync::atomic::AtomicU32::new(0),
        zero_padding: AtomicBool::new(false),
    };
    let buf = encode_erofs(&root, bs, &tmp, Some(opts))?;
    if (buf.len() as u64) > dev.size() {
        return Err(Error::new("mkfs: image is too small for EROFS metadata"));
    }
    let total = (dev.size() / bs) as u32;
    // Patch blocks field to the full device capacity.
    let mut buf = buf;
    wr_le32(&mut buf[SUPER_OFFSET as usize..], 0x24, total);
    dev.write_at(&buf, 0)?;
    let used = buf.len() as u64;
    if dev.size() > used {
        zero_range(dev, used, dev.size())?;
    }
    Ok(())
}

/// Helper for tests/API: build an EROFS image from a raw in-memory tree map
/// of path -> bytes is intentionally not exposed; the public API uses mkfs
/// followed by normal write operations.
#[allow(dead_code)]
fn _unused(_: &[u8]) {}
