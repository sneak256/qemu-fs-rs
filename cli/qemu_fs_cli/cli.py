"""Command line front-end for qemu-fs.

This lives in its own distribution, ``qemu-fs-cli``, which depends on the
``qemu-fs`` library: installing the library does not put a CLI on your PATH,
installing ``qemu-fs-cli`` gives you the ``qemu-fs`` command (and
``python -m qemu_fs_cli``).  The Rust binary under src/bin mirrors the same
commands for cargo installs.

Every path-taking command accepts two spellings:

    qemu-fs ls disk.qcow2 /etc
    qemu-fs ls disk.qcow2:/etc
"""
import argparse
import json
import os
import posixpath
import sys

import qemu_fs

SUMMARY = (
    "Read, write and format disk images (qcow2, raw, vmdk, vhdx, Android "
    "sparse) and the ext4/FAT/exFAT/NTFS/EROFS/ISO9660/SquashFS/APFS filesystems "
    "inside them (ext4/FAT/NTFS/EROFS/ISO9660 read-write; exFAT/SquashFS/APFS "
    "read-only; mkfs formats ext4/FAT/EROFS/ISO9660), plus LVM2 logical volumes and "
    "Android super logical partitions - no root, no mount, no FUSE."
)


def _version():
    # Prefer the compiled extension version: a stale dist-info from an older
    # install may still be on disk when the .so is replaced in place.
    try:
        return qemu_fs.version()
    except Exception:
        pass
    try:
        from importlib.metadata import version

        return version("qemu-fs")
    except Exception:
        return getattr(qemu_fs, "__version__", "unknown")


def _slot_type(value):
    if not value.isdigit() or int(value) > 0xFFFFFFFF:
        raise argparse.ArgumentTypeError(
            f"invalid --super-slot value {value!r} (expected a non-negative integer)"
        )
    return int(value)


def _entry(e):
    return {
        "name": e.name,
        "path": e.path,
        "is_dir": e.is_dir,
        "is_symlink": getattr(e, "is_symlink", False),
        "size": e.size,
        "mode": e.mode,
        "mode_str": f"{e.mode & 0o7777:04o}",
        "inode": e.inode,
        "inode64": getattr(e, "inode64", e.inode),
        "nlink": getattr(e, "nlink", None),
        "mtime": e.mtime,
        "mtime_unix": getattr(e, "mtime_unix", 0),
        "link_target": getattr(e, "link_target", None),
    }


def _print_json(obj):
    print(json.dumps(obj, ensure_ascii=False, indent=2, default=str))


def _norm(path):
    if path is None or path == "":
        return "/"
    return path if path.startswith("/") else "/" + path


def _split_target(text):
    """Split `image:/path` into ("image", "/path").

    Only the exact sequence `:/` separates.  A bare colon is legal in file
    names (`disk-2026-12-15T14:00:00.qcow2`, `weird:name.img`) and must not be
    treated as a separator, and a single-letter left side is a Windows drive
    letter rather than a path.
    """
    i = text.find(":/")
    if i > 0:
        left = text[:i]
        drive = len(left) == 1 and left.isalpha()
        if not drive:
            return left, text[i + 1:]
    return text, None


def _target(args, rest, minimum=0, maximum=1):
    """Resolve (image, [in-image paths]) from `image[:/path]` plus rest args.

    Returns (image, paths) where paths has at least `minimum` and at most
    `maximum` entries; the embedded `:/path` counts as one.
    """
    image, embedded = _split_target(args.image)
    paths = ([embedded] if embedded is not None else []) + list(rest)
    if len(paths) < minimum:
        raise SystemExit(f"qemu-fs: error: {args.cmd}: missing path argument")
    if len(paths) > maximum:
        raise SystemExit(
            f"qemu-fs: error: {args.cmd}: too many path arguments "
            f"(give either image:/path or image and path, not both)"
        )
    return image, paths


def _open(args, writable=False, backup=False):
    image, _ = _split_target(args.image)
    if backup or (writable and getattr(args, "backup_strict", False)):
        if getattr(args, "backup_strict", False):
            # Library-level strict policy: refuse to overwrite an existing .bak.
            use_backup = True
        else:
            bak = image + ".bak"
            if os.path.exists(bak):
                print(
                    f"qemu-fs: note: backup {bak} already exists; keeping it "
                    f"(use --backup-strict to refuse instead)",
                    file=sys.stderr,
                )
                use_backup = False
            else:
                use_backup = True
    else:
        use_backup = False
    return qemu_fs.open(
        image,
        format=args.format,
        writable=writable,
        backup=use_backup,
        allow_backing=args.allow_backing,
    )


def _select_lv(img, name):
    vols = img.logical_volumes()
    matches = [v for v in vols if name in (v.name, f"{v.vg}/{v.name}")]
    if not matches:
        known = ", ".join(f"{v.vg}/{v.name}" for v in vols) or "none"
        raise SystemExit(f"qemu-fs: error: logical volume {name!r} not found (available: {known})")
    if len(matches) > 1:
        raise SystemExit(f"qemu-fs: error: logical volume name {name!r} is ambiguous; use vg/name")
    lv = matches[0]
    if not lv.available:
        raise SystemExit(f"qemu-fs: error: logical volume {lv.vg}/{lv.name} is not readable: {lv.reason}")
    return lv


def _fs(args, writable=False, backup=False):
    img = _open(args, writable=writable, backup=backup)
    lv = getattr(args, "lv", None)
    sp = getattr(args, "super_partition", None)
    ss = getattr(args, "super_slot", None)
    if lv:
        if getattr(args, "partition", None) is not None:
            raise SystemExit("qemu-fs: error: --partition cannot be combined with --lv")
        if sp is not None or ss is not None:
            raise SystemExit("qemu-fs: error: --lv cannot be combined with --super-partition/--super-slot")
        return _select_lv(img, lv).open().filesystem()
    partition = getattr(args, "partition", None)
    if partition is not None and (sp is not None or ss is not None):
        raise SystemExit("qemu-fs: error: --partition cannot be combined with --super-partition/--super-slot")
    if partition is not None:
        parts = img.partitions()
        if not any(part.index == partition for part in parts):
            known = ", ".join(str(part.index) for part in parts) or "none"
            image, _ = _split_target(args.image)
            raise SystemExit(
                f"qemu-fs: error: partition {partition} not found; partitions are numbered "
                f"from 1 (available: {known}; run `qemu-fs partitions {image}`)"
            )
    return img.filesystem(
        partition=partition,
        super_partition=sp,
        super_slot=ss,
    )


# ---------------------------------------------------------------- read side


def _cmd_info(args):
    img = _open(args)
    info = img.info()
    if args.json:
        _print_json(info)
    else:
        print(f"format: {info['format']}")
        print(f"size:   {info['size']} bytes")
        for k, v in info["details"].items():
            print(f"{k}: {v}")


def _cmd_partitions(args):
    img = _open(args)
    parts = [
        {
            "index": p.index,
            "scheme": p.scheme,
            "kind": p.kind,
            "start": p.start,
            "length": p.length,
            "label": p.label,
        }
        for p in img.partitions()
    ]
    if args.json:
        _print_json(parts)
    elif not parts:
        print("no partition table found")
    else:
        for p in parts:
            print(f"{p['index']}: {p['kind']} @ {p['start']} ({p['length']} bytes) {p['label']}")


def _cmd_lvs(args):
    img = _open(args)
    vols = []
    for lv in img.logical_volumes():
        vols.append({
            "vg": lv.vg,
            "name": lv.name,
            "uuid": lv.uuid,
            "size": lv.size,
            "status": lv.status,
            "available": bool(lv.available),
            "reason": lv.reason,
        })
    if args.json:
        _print_json(vols)
        return
    if not vols:
        print("no LVM2 logical volumes found")
        return
    for v in vols:
        state = "ok" if v["available"] else f"unavailable ({v['reason']})"
        status = ",".join(v["status"]) if isinstance(v["status"], (list, tuple)) else v["status"]
        print(f"{v['vg']}/{v['name']} size={v['size']} status={status} {state}")


def _cmd_superls(args):
    if getattr(args, "super_partition", None) is not None:
        raise SystemExit("qemu-fs: error: --super-partition cannot be used with superls (use --super-slot to choose a metadata slot)")
    img = _open(args)
    slot = getattr(args, "super_slot", None)
    rows = []
    for sp in img.super_partitions(slot=slot):
        row = {
            "name": sp.name,
            "group": sp.group,
            "slot": sp.slot,
            "attributes": sp.attributes,
            "size": sp.size,
            "readonly": bool(sp.readonly),
            "disabled": bool(sp.disabled),
            "available": bool(sp.available),
            "reason": sp.reason,
        }
        if sp.available:
            try:
                row["filesystem"] = sp.filesystem().kind_name
            except Exception:
                row["filesystem"] = None
        rows.append(row)
    if args.json:
        _print_json(rows)
        return
    if not rows:
        print("no Android super LP metadata found")
        return
    for r in rows:
        state = "ok" if r["available"] else f"unavailable ({r['reason']})"
        fsname = r.get("filesystem")
        suffix = f" fs={fsname}" if fsname else ""
        flags = []
        if r["readonly"]:
            flags.append("readonly")
        if r["disabled"]:
            flags.append("disabled")
        fl = (" [" + ",".join(flags) + "]") if flags else ""
        print(f"{r['name']} group={r['group']} slot={r['slot']} size={r['size']}{fl} {state}{suffix}")


def _cmd_ls(args):
    _, paths = _target(args, args.rest)
    fs = _fs(args)
    entries = [_entry(e) for e in fs.ls(_norm(paths[0] if paths else "/"))]
    if args.json:
        _print_json(entries)
    elif not entries:
        print("(empty)")
    else:
        for e in entries:
            t = "d" if e["is_dir"] else ("l" if e["is_symlink"] else "-")
            print(f"{t} {(e['mode'] & 0o7777):04o} {e['size']:>12} {e['path']}")


def _cmd_cat(args):
    _, paths = _target(args, args.rest, minimum=1, maximum=1)
    fs = _fs(args)
    data = fs.read_file(_norm(paths[0]))
    if args.text:
        sys.stdout.write(data.decode("utf-8", "replace"))
    else:
        sys.stdout.buffer.write(data)


def _cmd_extract(args):
    fs = _fs(args)
    n = fs.extract(args.dest, overwrite=args.overwrite,
                   allow_symlinks=args.allow_symlinks,
                   allow_absolute_symlinks=args.allow_absolute_symlinks,
                   preserve=not args.no_preserve)
    print(f"extracted {n} entries to {args.dest}")


def _cmd_probe(args):
    image, _ = _split_target(args.image)
    cands = qemu_fs.probe(image)
    if args.json:
        _print_json(cands)
    else:
        for c in cands:
            print(f"{c['format']} {c['confidence']}")


def _cmd_walk(args):
    if not (1 <= args.depth <= 32):
        raise SystemExit(
            f"qemu-fs: error: --depth must be between 1 and 32 (got {args.depth})"
        )
    _, paths = _target(args, args.rest)
    fs = _fs(args)
    root = _norm(paths[0] if paths else "/")
    entries = [_entry(e) for e in fs.walk(root, max_depth=args.depth)]
    root_depth = len([x for x in root.split("/") if x])
    def _depth(p):
        return len([x for x in p.split("/") if x])
    truncated = False
    for e in entries:
        if e["is_dir"] and _depth(e["path"]) - root_depth >= args.depth:
            try:
                if fs.ls(e["path"]):
                    truncated = True
                    break
            except Exception:
                pass
    if args.json:
        _print_json(entries)
    else:
        for e in entries:
            print(e["path"])
    if truncated:
        print(
            f"qemu-fs: note: depth limit {args.depth} reached; "
            f"pass --depth N (max 32) to list deeper directories",
            file=sys.stderr,
        )


def _cmd_fsinfo(args):
    fs = _fs(args)
    info = {k: _as_number(v) for k, v in fs.info().items()}
    caps = fs.capabilities()
    if args.json:
        info["capabilities"] = caps
        _print_json(info)
    else:
        print(f"kind: {fs.kind_name}")
        for k, v in info.items():
            print(f"{k}: {v}")
        print("capabilities:")
        for k, v in caps.items():
            print(f"  {k}: {v}")


def _as_number(value):
    """Turn the decimal strings fs.info() returns into numbers for --json."""
    text = str(value).strip()
    if text.isdigit():
        return int(text)
    return value


def _fmt_value(raw):
    """Readable form of an xattr value: quoted text, or hex when binary."""
    body = raw.rstrip(b"\x00")
    try:
        text = body.decode("utf-8")
    except UnicodeDecodeError:
        return f"0x{raw.hex()}"
    if all(0x20 <= ord(c) < 0x7F for c in text):
        return json.dumps(text)
    return f"0x{raw.hex()}"


def _xattrs(fs, path):
    """(values, supported) for `path`; supported reflects filesystem capability."""
    if not fs.supports("xattr"):
        return {}, False
    names = fs.listxattr(path)
    out = {}
    for n in names:
        try:
            out[n] = fs.getxattr(path, n)
        except Exception as e:
            raise RuntimeError(f"xattr {n!r} on {path}: {e}")
    return out, True


def _json_xattr(raw):
    """Text when the value is printable, hex otherwise."""
    body = raw.rstrip(b"\x00")
    try:
        text = body.decode("utf-8")
    except UnicodeDecodeError:
        return "0x" + raw.hex()
    if all(0x20 <= ord(c) < 0x7F for c in text):
        return text
    return "0x" + raw.hex()


def _cmd_stat(args):
    _, paths = _target(args, args.rest, minimum=1, maximum=1)
    fs = _fs(args)
    p = _norm(paths[0])
    d = _entry(fs.stat(p, follow=not args.no_follow))
    skipped_xattr = bool(args.no_follow and d["is_symlink"])
    if skipped_xattr:
        xa, supported = {}, fs.supports("xattr")
    else:
        xa, supported = _xattrs(fs, p)
    if args.json:
        d["xattrs"] = {n: _json_xattr(v) for n, v in xa.items()}
        d["xattr_supported"] = supported
        d["xattr_note"] = "symlink not followed" if skipped_xattr else None
        _print_json(d)
        return
    kind = "dir" if d["is_dir"] else ("symlink" if d["is_symlink"] else "file")
    print(f"path:  {d['path']}")
    print(f"type:  {kind}")
    print(f"inode: {d.get('inode64', d['inode'])}")
    nlink = d["nlink"]
    print(f"nlink: {nlink if nlink is not None else 'n/a'}")
    print(f"mode:  {d['mode'] & 0o7777:04o}")
    print(f"size:  {d['size']}")
    print(f"mtime: {d['mtime']}")
    if d["link_target"] is not None:
        print(f"link:  -> {d['link_target']}")
    if skipped_xattr:
        print("xattr: n/a (symlink not followed; omit --no-follow to read the target)")
    elif not supported:
        print("xattr: n/a (filesystem has no extended attributes)")
    elif not xa:
        print("xattr: none on this inode")
    else:
        for n, v in xa.items():
            print(f"xattr: {n} = {_fmt_value(v)}")


# --------------------------------------------------------------- write side


def _host_xattrs(path):
    """Extended attributes of a host file; [] where the platform lacks them."""
    if not hasattr(os, "listxattr"):
        return []
    try:
        names = os.listxattr(path, follow_symlinks=False)
    except OSError:
        return []
    out = []
    for n in names:
        try:
            out.append((n, os.getxattr(path, n, follow_symlinks=False)))
        except OSError:
            continue
    return out


def _cmd_put(args):
    image, embedded = _split_target(args.image)
    rest = list(args.rest)
    if embedded is not None:
        if len(rest) != 1:
            raise SystemExit(
                "qemu-fs: error: put: give either `<image> <hostfile> <image-dest>` "
                "or `<image>:/<image-dest> <hostfile>`"
            )
        source, dest = rest[0], embedded
    else:
        if len(rest) != 2:
            raise SystemExit(
                "qemu-fs: error: put: give either `<image> <hostfile> <image-dest>` "
                "or `<image>:/<image-dest> <hostfile>`"
            )
        source, dest = rest
    # A destination like ./tree/a.txt is almost certainly a swapped host path:
    # the target inside the image should be absolute (/tree/a.txt) or a bare
    # name. Catch it before opening the image writable or creating a backup.
    if not dest.startswith("/") and os.path.exists(dest):
        raise SystemExit(
            f"qemu-fs: error: put: destination {dest!r} is an existing host path; "
            f"put copies FROM the host INTO the image.\n"
            f"  usage: qemu-fs put <image> <hostfile> <image-dest>\n"
            f"     or: qemu-fs put <image>:/<image-dest> <hostfile>"
        )
    try:
        src = open(source, "rb")
    except OSError as e:
        raise SystemExit(f"qemu-fs: error: put: cannot read host file {source!r}: {e}")
    with src:
        fs = _fs(args, writable=True, backup=args.backup)
        dest_path = "/" + posixpath.normpath("/" + _norm(dest).lstrip("/")).lstrip("/")
        with fs.open(dest_path, "wb") as dst:
            while True:
                chunk = src.read(1 << 20)
                if not chunk:
                    break
                dst.write(chunk)
        if args.mode is not None or args.mtime is not None:
            fs.set_meta(dest_path, mode=args.mode, mtime=args.mtime)
        host = _host_xattrs(source)
        if args.preserve_xattr:
            for name, value in host:
                fs.setxattr(dest_path, name, value)
        for item in args.xattr or []:
            if "=" not in item:
                raise SystemExit("qemu-fs: error: --xattr expects NAME=VALUE")
            name, value = item.split("=", 1)
            fs.setxattr(dest_path, name, value.encode())
        if host and not args.preserve_xattr and not args.xattr and not args.no_xattr_note:
            names = ", ".join(n for n, _ in host)
            print(
                f"qemu-fs: note: source has xattr ({names}); not copied "
                f"(pass --preserve-xattr to copy it)",
                file=sys.stderr,
            )
    print(f"copied host {source} -> image:{dest_path} (image {image})")


def _cmd_mkdir(args):
    _, paths = _target(args, args.rest, minimum=1, maximum=1)
    fs = _fs(args, writable=True, backup=args.backup)
    fs.mkdir(_norm(paths[0]), mode=args.mode, parents=args.parents)
    print(f"created {paths[0]}")


def _cmd_rm(args):
    _, paths = _target(args, args.rest, minimum=1, maximum=1)
    p = _norm(paths[0])
    if p == "/":
        raise SystemExit("qemu-fs: error: refusing to remove /")
    fs = _fs(args, writable=True, backup=args.backup)
    fs.remove(p)
    print(f"removed {paths[0]}")


def _cmd_link(args):
    _, embedded = _split_target(args.image)
    rest = list(args.rest)
    if embedded is not None:
        if len(rest) != 1:
            raise SystemExit("qemu-fs: error: link: give either image:/src dst or image src dst")
        src, dst = embedded, rest[0]
    else:
        if len(rest) != 2:
            raise SystemExit("qemu-fs: error: link: give either image:/src dst or image src dst")
        src, dst = rest
    fs = _fs(args, writable=True, backup=args.backup)
    fs.link(_norm(src), _norm(dst))
    print(f"linked {src} -> {dst}")


def _src_dst(args, verb):
    _, embedded = _split_target(args.image)
    rest = list(args.rest)
    if embedded is not None:
        if len(rest) != 1:
            raise SystemExit(f"qemu-fs: error: {verb}: give either image:/src dst or image src dst")
        src, dst = embedded, rest[0]
    else:
        if len(rest) != 2:
            raise SystemExit(f"qemu-fs: error: {verb}: give either image:/src dst or image src dst")
        src, dst = rest
    return src, dst


def _dst_target(args, verb):
    _, embedded = _split_target(args.image)
    rest = list(args.rest)
    if embedded is not None:
        if len(rest) != 1:
            raise SystemExit(f"qemu-fs: error: {verb}: give either image:/path arg or image path arg")
        return embedded, rest[0]
    if len(rest) != 2:
        raise SystemExit(f"qemu-fs: error: {verb}: give either image:/path arg or image path arg")
    return rest


def _cmd_rename(args):
    src, dst = _src_dst(args, "rename")
    fs = _fs(args, writable=True, backup=args.backup)
    fs.rename(_norm(src), _norm(dst))
    print(f"renamed {src} -> {dst}")


def _cmd_chmod(args):
    path, mode_text = _dst_target(args, "chmod")
    try:
        mode = int(mode_text, 8)
    except ValueError:
        raise SystemExit(f"qemu-fs: error: bad octal mode {mode_text!r}")
    fs = _fs(args, writable=True, backup=args.backup)
    fs.chmod(_norm(path), mode)
    print(f"chmod {mode:04o} {path}")


def _cmd_truncate(args):
    path, size_text = _dst_target(args, "truncate")
    try:
        size = _size(size_text)
    except ValueError:
        raise SystemExit(f"qemu-fs: error: bad size {size_text!r}")
    fs = _fs(args, writable=True, backup=args.backup)
    fs.truncate(_norm(path), size)
    print(f"truncated {path} to {size} bytes")


def _cmd_readlink(args):
    _, paths = _target(args, args.rest, minimum=1, maximum=1)
    fs = _fs(args)
    print(fs.readlink(_norm(paths[0])))


def _cmd_symlink(args):
    path, target = _dst_target(args, "symlink")
    fs = _fs(args, writable=True, backup=args.backup)
    fs.symlink(_norm(path), target)
    print(f"symlink {path} -> {target}")


def _cmd_import(args):
    _, embedded = _split_target(args.image)
    rest = list(args.rest)
    if args.overwrite and args.skip_existing:
        raise SystemExit(
            "qemu-fs: error: import-tree: --overwrite and --skip-existing are mutually exclusive"
        )
    if embedded is not None:
        if len(rest) != 1:
            raise SystemExit(
                "qemu-fs: error: import-tree: give either image:/dest source or image source [dest]")
        source, dest = rest[0], embedded
    elif len(rest) == 2:
        source, dest = rest
    elif len(rest) == 1:
        source, dest = rest[0], "/"
    else:
        raise SystemExit(
            "qemu-fs: error: import-tree: give either image:/dest source or image source [dest]")
    if not os.path.exists(source):
        raise SystemExit(f"qemu-fs: error: import-tree: source directory not found: {source}")
    if not os.path.isdir(source):
        raise SystemExit(f"qemu-fs: error: import-tree: source {source} is not a directory")
    fs = _fs(args, writable=True, backup=args.backup)
    norm_dest = "/" + posixpath.normpath("/" + _norm(dest).lstrip("/")).lstrip("/")
    base = "" if norm_dest == "/" else norm_dest.rstrip("/")
    n = fs.import_tree(source, base or None, overwrite=args.overwrite,
                       skip_existing=args.skip_existing)
    print(f"imported {n} files/symlinks from {source} into {norm_dest}")


def _cmd_xattr(args):
    _, paths = _target(args, args.rest, minimum=1, maximum=1)
    fs = _fs(args)
    p = _norm(paths[0])
    # stat first: a missing path is an error, not "this filesystem has no
    # extended attributes"
    fs.stat(p, follow=True)
    xa, supported = _xattrs(fs, p)
    if args.json:
        _print_json({n: _json_xattr(v) for n, v in xa.items()})
        return
    if not supported:
        print(f"{p}: filesystem has no extended attributes")
        return
    if not xa:
        print(f"{p}: no extended attributes on this inode")
        return
    for n, v in xa.items():
        print(f"{n} = {_fmt_value(v)}")


def _cmd_getxattr(args):
    _, paths = _target(args, args.rest, minimum=2, maximum=2)
    fs = _fs(args)
    sys.stdout.buffer.write(fs.getxattr(_norm(paths[0]), paths[1]))
    # Keep piped output byte exact, but do not glue the value to the next
    # prompt when a terminal is reading.
    if sys.stdout.isatty():
        sys.stdout.buffer.write(b"\n")
    sys.stdout.flush()


def _cmd_setxattr(args):
    _, paths = _target(args, args.rest, minimum=3, maximum=3)
    p, name, text = paths
    if args.hex:
        value = bytes.fromhex(text)
    else:
        value = text.encode()
        if args.nul:
            value += b"\x00"
    fs = _fs(args, writable=True, backup=args.backup)
    fs.setxattr(_norm(p), name, value)
    print(f"set {name} on {p} ({len(value)} bytes)")


def _cmd_rmxattr(args):
    _, paths = _target(args, args.rest, minimum=2, maximum=2)
    p, name = paths
    fs = _fs(args, writable=True, backup=args.backup)
    fs.removexattr(_norm(p), name)
    print(f"removed {name} from {p}")


def _size(text):
    text = str(text).strip().lower()
    mult = 1
    if text.endswith("k") or text.endswith("m") or text.endswith("g"):
        mult = {"k": 1 << 10, "m": 1 << 20, "g": 1 << 30}[text[-1]]
        text = text[:-1]
    return int(text) * mult


def _cmd_streams(args):
    _, paths = _target(args, args.rest, minimum=1, maximum=1)
    fs = _fs(args)
    p = _norm(paths[0])
    fs.stat(p, follow=True)
    st = fs.streams(p)
    if args.json:
        _print_json([{"name": n, "size": sz} for n, sz in st])
        return
    for n, sz in st:
        print(f"{n or '(default)'} {sz}")


def _cmd_getstream(args):
    _, paths = _target(args, args.rest, minimum=2, maximum=2)
    fs = _fs(args)
    data = fs.read_stream(_norm(paths[0]), paths[1])
    sys.stdout.buffer.write(data)
    if sys.stdout.isatty():
        sys.stdout.buffer.write(b"\n")
    sys.stdout.flush()


def _cmd_setstream(args):
    _, paths = _target(args, args.rest, minimum=3, maximum=3)
    p, name, text = paths
    if args.hex:
        value = bytes.fromhex(text)
    else:
        value = text.encode()
        if args.nul:
            value += b"\x00"
    fs = _fs(args, writable=True, backup=args.backup)
    fs.write_stream(_norm(p), name, value)
    print(f"set stream {name} on {p} ({len(value)} bytes)")


def _cmd_putstream(args):
    _, paths = _target(args, args.rest, minimum=3, maximum=3)
    p, name, source = paths
    with open(source, "rb") as f:
        data = f.read()
    fs = _fs(args, writable=True, backup=args.backup)
    fs.write_stream(_norm(p), name, data)
    print(f"wrote {source} to stream {name} on {p} ({len(data)} bytes)")


def _cmd_truncstream(args):
    _, paths = _target(args, args.rest, minimum=3, maximum=3)
    p, name, size_text = paths
    fs = _fs(args, writable=True, backup=args.backup)
    fs.truncate_stream(_norm(p), name, _size(size_text))
    print(f"truncated stream {name} on {p} to {_size(size_text)} bytes")


def _cmd_rmstream(args):
    _, paths = _target(args, args.rest, minimum=2, maximum=2)
    p, name = paths
    fs = _fs(args, writable=True, backup=args.backup)
    fs.delete_stream(_norm(p), name)
    print(f"removed stream {name} from {p}")


def _cmd_mkfs(args):
    image, _ = _split_target(args.image)
    use_backup = args.backup or args.backup_strict
    if use_backup:
        bak = image + ".bak"
        if os.path.exists(bak):
            if args.backup_strict:
                raise SystemExit(
                    f"qemu-fs: error: backup file {bak} already exists; "
                    f"move it away or omit --backup-strict"
                )
            print(
                f"qemu-fs: note: backup {bak} already exists; keeping it "
                f"(use --backup-strict to refuse instead)",
                file=sys.stderr,
            )
            use_backup = False
    img = qemu_fs.mkfs(
        image,
        args.fstype,
        size=_size(args.size) if args.size else None,
        label=args.label,
        block_size=args.block_size,
        fat_bits=args.fat_bits,
        force=args.force,
        backup=use_backup,
    )
    fs = img.filesystem()
    print(f"formatted {image}: {fs.kind_name}")


def main(argv=None):
    if argv is None:
        argv = sys.argv[1:]
    # Global options are accepted before or after the subcommand. argparse
    # normally requires them before it, so hoist them to the front in one pass.
    argv = list(argv)
    value_opts = {"--lv", "--super-partition", "--super-slot", "--partition", "--format", "-f"}
    flag_opts = {"--json", "--allow-backing"}
    hoisted = []
    rest_argv = []
    missing_value = None
    i = 0
    while i < len(argv):
        a = argv[i]
        name = a.split("=", 1)[0]
        if name in value_opts:
            if "=" in a:
                hoisted.append(a)
                i += 1
                continue
            if i + 1 >= len(argv):
                missing_value = a
                break
            hoisted.extend([a, argv[i + 1]])
            i += 2
            continue
        if name in flag_opts:
            hoisted.append(a)
            i += 1
            continue
        rest_argv.append(a)
        i += 1
    argv = hoisted + rest_argv
    p = argparse.ArgumentParser(prog="qemu-fs", description=SUMMARY)
    p.add_argument("--version", action="version", version=f"%(prog)s {_version()}")
    p.add_argument("--json", action="store_true", help="machine readable output (read/inspection commands)")
    p.add_argument("--partition", type=int, default=None, metavar="N",
                   help="select partition N from the image (numbered from 1)")
    p.add_argument("--lv", default=None, metavar="NAME",
                   help="operate inside LVM2 logical volume NAME (name or vg/name)")
    p.add_argument("--super-partition", default=None, metavar="NAME",
                   help="operate inside Android super logical partition NAME")
    p.add_argument("--super-slot", type=_slot_type, default=None, metavar="N",
                   help="metadata slot index for Android super images")
    p.add_argument("--allow-backing", action="store_true", help="open qcow2 backing files")
    p.add_argument("-f", "--format", default=None, help="force image format instead of probing")
    sub = p.add_subparsers(dest="cmd", required=True)

    def _add_backup(q):
        q.add_argument(
            "--backup", action="store_true",
            help="write image.bak before modifying; an existing image.bak is kept/reused "
                 "(use --backup-strict to refuse instead)",
        )
        q.add_argument(
            "--backup-strict", action="store_true",
            help="refuse to write when image.bak already exists",
        )

    def cmd(name, help, fn, paths=True):
        q = sub.add_parser(name, help=help)
        q.add_argument("image", help="image or image:/path")
        if paths:
            q.add_argument("rest", nargs="*", metavar="path")
        q.set_defaults(func=fn)
        return q

    q = cmd("info", "show format metadata", _cmd_info, paths=False)
    q = cmd("partitions", "list partitions", _cmd_partitions, paths=False)
    q = cmd("lvs", "list LVM2 logical volumes", _cmd_lvs, paths=False)
    q = cmd("superls", "list Android super logical partitions", _cmd_superls, paths=False)
    q = cmd("probe", "show candidate formats", _cmd_probe, paths=False)

    q = cmd("ls", "list a directory", _cmd_ls)

    q = cmd("cat", "print a file", _cmd_cat)
    q.add_argument("--text", action="store_true", help="decode UTF-8 instead of raw bytes")

    q = cmd("stat", "inode, hard link count and xattrs of one path", _cmd_stat)
    q.add_argument("--no-follow", action="store_true", help="stat the symlink itself")

    q = cmd("walk", "walk a tree", _cmd_walk)
    q.add_argument("--depth", type=int, default=2)

    q = cmd("fsinfo", "show filesystem metadata", _cmd_fsinfo, paths=False)

    q = cmd("xattr", "list extended attributes", _cmd_xattr)

    q = cmd("getxattr", "print one extended attribute's raw value", _cmd_getxattr)

    q = cmd("setxattr", "set an extended attribute (e.g. security.selinux)", _cmd_setxattr)
    q.add_argument("--hex", action="store_true", help="value is hex, e.g. 753a6f...")
    q.add_argument("--nul", action="store_true", help="append a trailing NUL (SELinux labels)")
    _add_backup(q)

    q = cmd("rmxattr", "remove an extended attribute", _cmd_rmxattr)
    _add_backup(q)

    q = cmd("streams", "list data streams (NTFS alternate data streams)", _cmd_streams)

    q = cmd("getstream", "print one alternate data stream to stdout", _cmd_getstream)

    q = cmd("setstream", "write an alternate data stream from a text/hex value", _cmd_setstream)
    q.add_argument("--hex", action="store_true", help="value is hex")
    q.add_argument("--nul", action="store_true", help="append a trailing NUL")
    _add_backup(q)

    q = cmd("putstream", "write a host file into an alternate data stream", _cmd_putstream)
    _add_backup(q)

    q = cmd("truncstream", "truncate or sparsely extend an alternate data stream", _cmd_truncstream)
    _add_backup(q)

    q = cmd("rmstream", "remove an alternate data stream", _cmd_rmstream)
    _add_backup(q)

    q = sub.add_parser(
        "put",
        help="write a host file into the image",
        description=(
            "Copy one host file into the image. Two unambiguous spellings are accepted: "
            "`qemu-fs put <image> <hostfile> <image-dest>` or "
            "`qemu-fs put <image>:/<image-dest> <hostfile>`. "
            "The positional order is always HOSTFILE then IMAGE-DEST."
        ),
        epilog=(
            "examples:\n"
            "  qemu-fs put disk.img ./host.conf /etc/host.conf\n"
            "  qemu-fs put disk.img:/etc/host.conf ./host.conf"
        ),
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    q.add_argument("image", help="image path, or image:/image-dest")
    q.add_argument("rest", nargs="*", metavar="HOSTFILE_OR_DEST",
                   help="HOSTFILE [IMAGE-DEST] when image is a bare path; otherwise HOSTFILE")
    q.set_defaults(func=_cmd_put)
    q.add_argument("--mode", type=lambda s: int(s, 8), default=None, help="permission bits, e.g. 755")
    q.add_argument("--mtime", type=int, default=None, help="mtime in Unix seconds")
    q.add_argument("--xattr", action="append", metavar="NAME=VALUE",
                   help="set an extended attribute (repeatable)")
    q.add_argument("--preserve-xattr", action="store_true",
                   help="copy the source file's host xattrs (e.g. security.selinux); "
                        "off by default")
    q.add_argument("--no-xattr-note", action="store_true",
                   help="do not warn when the source has xattrs that are not copied")
    _add_backup(q)

    q = cmd("import-tree", "copy a host directory tree into the image", _cmd_import)
    imp = q.add_mutually_exclusive_group()
    imp.add_argument("--overwrite", action="store_true",
                     help="merge existing directories and replace existing files/symlinks")
    imp.add_argument("--skip-existing", action="store_true",
                     help="merge existing directories and keep existing files/symlinks")
    _add_backup(q)

    q = cmd("mkdir", "create a directory", _cmd_mkdir)
    q.add_argument("-p", "--parents", action="store_true",
                   help="create missing parent directories like mkdir -p")
    q.add_argument("--mode", type=lambda s: int(s, 8), default=0o755)
    _add_backup(q)

    q = cmd("rm", "remove a file, symlink or empty directory", _cmd_rm)
    _add_backup(q)

    q = cmd("link", "create a hard link", _cmd_link)
    _add_backup(q)

    q = cmd("rename", "rename or move a file or directory", _cmd_rename)
    _add_backup(q)

    q = cmd("chmod", "change permission bits", _cmd_chmod)
    _add_backup(q)

    q = cmd("truncate", "truncate or sparsely extend a file", _cmd_truncate)
    _add_backup(q)

    q = cmd("symlink", "create a symbolic link", _cmd_symlink)
    _add_backup(q)

    q = cmd("readlink", "print a symbolic link's target", _cmd_readlink)

    q = sub.add_parser("extract", help="extract a tree, preserving mode/mtime")
    q.add_argument("image")
    q.add_argument("dest")
    q.add_argument("--overwrite", action="store_true")
    q.add_argument("--allow-symlinks", action="store_true")
    q.add_argument("--allow-absolute-symlinks", action="store_true",
                   help="keep absolute symlink targets (chroot images only; "
                        "requires --allow-symlinks)")
    q.add_argument("--no-preserve", action="store_true", help="do not restore mode/mtime")
    q.set_defaults(func=_cmd_extract)

    q = sub.add_parser("mkfs", help="format a raw disk image as ext4, FAT, EROFS or ISO 9660")
    q.add_argument("image")
    q.add_argument("fstype", choices=["ext4", "fat", "fat12", "fat16", "fat32", "erofs", "iso", "iso9660"])
    q.add_argument("--size", help="size for a new raw image, e.g. 64M (only when creating)")
    q.add_argument("--label", default=None)
    q.add_argument("--block-size", type=int, default=None, help="block size (ext4/erofs: 4096 only)")
    q.add_argument("--fat-bits", type=int, choices=[12, 16, 32], default=None)
    q.add_argument("--force", action="store_true", help="overwrite an existing filesystem/partition table")
    _add_backup(q)
    q.set_defaults(func=_cmd_mkfs)

    if missing_value is not None:
        p.error(f"argument {missing_value}: expected one argument")
    args = p.parse_args(argv)
    json_cmds = {"info", "partitions", "lvs", "superls", "probe", "ls", "walk",
                 "fsinfo", "stat", "xattr", "streams"}
    if args.json and args.cmd not in json_cmds:
        p.error(f"--json is not supported by `{args.cmd}` (supported: {', '.join(sorted(json_cmds))})")
    try:
        args.func(args)
    except Exception as e:
        print(f"qemu-fs: error: {e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())