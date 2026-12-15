"""Command line front-end shipped inside the wheel.

The Rust binary under src/bin is for cargo installs; this module mirrors the
read/query operations on top of the Python extension so `pip install` gives a
working `qemu-fs` command with no extra build step.
"""
import argparse
import json
import sys

import qemu_fs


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


def _entry(e):
    return {
        "name": e.name,
        "path": e.path,
        "is_dir": e.is_dir,
        "is_symlink": getattr(e, "is_symlink", False),
        "size": e.size,
        "mode": e.mode,
        "inode": e.inode,
        "mtime": e.mtime,
        "link_target": getattr(e, "link_target", None),
    }


def _print_json(obj):
    print(json.dumps(obj, ensure_ascii=False, indent=2, default=str))


def _norm(path):
    return path if path.startswith("/") else "/" + path


def _open_read(path, allow_backing, format=None):
    return qemu_fs.open(path, format=format, allow_backing=allow_backing)


def _cmd_info(args):
    img = _open_read(args.image, args.allow_backing, args.format)
    info = img.info()
    if args.json:
        _print_json(info)
    else:
        print(f"format: {info['format']}")
        print(f"size:   {info['size']} bytes")
        for k, v in info["details"].items():
            print(f"{k}: {v}")


def _cmd_partitions(args):
    img = _open_read(args.image, args.allow_backing, args.format)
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
    else:
        for p in parts:
            print(f"{p['index']}: {p['kind']} @ {p['start']} ({p['length']} bytes) {p['label']}")


def _cmd_ls(args):
    img = _open_read(args.image, args.allow_backing, args.format)
    fs = img.filesystem(partition=args.partition)
    entries = [_entry(e) for e in fs.ls(_norm(args.path))]
    if args.json:
        _print_json(entries)
    else:
        for e in entries:
            t = "d" if e["is_dir"] else ("l" if e["is_symlink"] else "-")
            print(f"{t} {(e['mode'] & 0o7777):04o} {e['size']:>12} {e['path']}")


def _cmd_cat(args):
    img = _open_read(args.image, args.allow_backing, args.format)
    fs = img.filesystem(partition=args.partition)
    data = fs.read_file(_norm(args.path))
    if args.text:
        sys.stdout.write(data.decode("utf-8", "replace"))
    else:
        sys.stdout.buffer.write(data)


def _cmd_extract(args):
    img = _open_read(args.image, args.allow_backing, args.format)
    fs = img.filesystem(partition=args.partition)
    n = fs.extract(args.dest, overwrite=args.overwrite,
                   allow_symlinks=args.allow_symlinks,
                   allow_absolute_symlinks=args.allow_absolute_symlinks,
                   preserve=not args.no_preserve)
    print(f"extracted {n} entries to {args.dest}")


def _cmd_probe(args):
    cands = qemu_fs.probe(args.image)
    if args.json:
        _print_json(cands)
    else:
        for c in cands:
            print(f"{c['format']} {c['confidence']}")


def _cmd_walk(args):
    img = _open_read(args.image, args.allow_backing, args.format)
    fs = img.filesystem(partition=args.partition)
    entries = [_entry(e) for e in fs.walk(_norm(args.path), max_depth=args.depth)]
    if args.json:
        _print_json(entries)
    else:
        for e in entries:
            print(e["path"])


def _cmd_fsinfo(args):
    img = _open_read(args.image, args.allow_backing, args.format)
    fs = img.filesystem(partition=args.partition)
    info = fs.info()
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


def _cmd_put(args):
    img = qemu_fs.open(args.image, format=args.format, writable=True, backup=args.backup,
                       allow_backing=args.allow_backing)
    fs = img.filesystem(partition=args.partition)
    with open(args.source, "rb") as f:
        fs.write_file(_norm(args.dest), f.read(), mode=args.mode, mtime=args.mtime)
    print(f"wrote {args.source} to {args.dest}")


def _size(text):
    text = str(text).strip().lower()
    mult = 1
    if text.endswith("k") or text.endswith("m") or text.endswith("g"):
        mult = {"k": 1 << 10, "m": 1 << 20, "g": 1 << 30}[text[-1]]
        text = text[:-1]
    return int(text) * mult


def _cmd_mkfs(args):
    img = qemu_fs.mkfs(
        args.image,
        args.fstype,
        size=_size(args.size) if args.size else None,
        label=args.label,
        block_size=args.block_size,
        fat_bits=args.fat_bits,
        force=args.force,
        backup=args.backup,
    )
    fs = img.filesystem()
    print(f"formatted {args.image}: {fs.kind_name}")


def _cmd_mkdir(args):
    img = qemu_fs.open(args.image, format=args.format, writable=True, backup=args.backup,
                       allow_backing=args.allow_backing)
    fs = img.filesystem(partition=args.partition)
    fs.mkdir(_norm(args.path), mode=args.mode)
    print(f"created {args.path}")


def main(argv=None):
    p = argparse.ArgumentParser(prog="qemu-fs", description="Read, write and format disk images (qcow2/raw/vmdk) and the ext4/FAT/NTFS/EROFS/SquashFS filesystems inside them - no root, no mount, no FUSE")
    p.add_argument("--version", action="version", version=f"%(prog)s {_version()}")
    p.add_argument("--json", action="store_true", help="machine readable output")
    p.add_argument("--allow-backing", action="store_true", help="open qcow2 backing files")
    p.add_argument("-f", "--format", default=None, help="force image format instead of probing")
    sub = p.add_subparsers(dest="cmd", required=True)

    q = sub.add_parser("info", help="show format metadata")
    q.add_argument("image")
    q.set_defaults(func=_cmd_info)

    q = sub.add_parser("partitions", help="list partitions")
    q.add_argument("image")
    q.set_defaults(func=_cmd_partitions)

    q = sub.add_parser("ls", help="list a directory")
    q.add_argument("image")
    q.add_argument("path", nargs="?", default="/")
    q.add_argument("--partition", type=int, default=None)
    q.set_defaults(func=_cmd_ls)

    q = sub.add_parser("cat", help="print a file")
    q.add_argument("image")
    q.add_argument("path")
    q.add_argument("--partition", type=int, default=None)
    q.add_argument("--text", action="store_true", help="decode UTF-8 instead of raw bytes")
    q.set_defaults(func=_cmd_cat)

    q = sub.add_parser("extract", help="extract a tree, preserving mode/mtime")
    q.add_argument("image")
    q.add_argument("dest")
    q.add_argument("--partition", type=int, default=None)
    q.add_argument("--overwrite", action="store_true")
    q.add_argument("--allow-symlinks", action="store_true")
    q.add_argument("--allow-absolute-symlinks", action="store_true",
                   help="keep absolute symlink targets (chroot images only; "
                        "requires --allow-symlinks)")
    q.add_argument("--no-preserve", action="store_true", help="do not restore mode/mtime")
    q.set_defaults(func=_cmd_extract)

    q = sub.add_parser("probe", help="show candidate formats")
    q.add_argument("image")
    q.set_defaults(func=_cmd_probe)

    q = sub.add_parser("walk", help="walk a tree")
    q.add_argument("image")
    q.add_argument("path", nargs="?", default="/")
    q.add_argument("--depth", type=int, default=2)
    q.add_argument("--partition", type=int, default=None)
    q.set_defaults(func=_cmd_walk)

    q = sub.add_parser("fsinfo", help="show filesystem metadata")
    q.add_argument("image")
    q.add_argument("--partition", type=int, default=None)
    q.set_defaults(func=_cmd_fsinfo)

    q = sub.add_parser("put", help="write a host file into the image")
    q.add_argument("image")
    q.add_argument("source")
    q.add_argument("dest")
    q.add_argument("--partition", type=int, default=None)
    q.add_argument("--mode", type=lambda s: int(s, 8), default=None, help="permission bits, e.g. 755")
    q.add_argument("--mtime", type=int, default=None, help="mtime in Unix seconds")
    q.add_argument("--backup", action="store_true", help="write image.bak before modifying")
    q.set_defaults(func=_cmd_put)

    q = sub.add_parser("mkfs", help="format a raw disk image as ext4 or FAT")
    q.add_argument("image")
    q.add_argument("fstype", choices=["ext4", "fat", "fat12", "fat16", "fat32"])
    q.add_argument("--size", help="size for a new raw image, e.g. 64M (only when creating)")
    q.add_argument("--label", default=None)
    q.add_argument("--block-size", type=int, default=None, help="ext4 block size (4096 only)")
    q.add_argument("--fat-bits", type=int, choices=[12, 16, 32], default=None)
    q.add_argument("--force", action="store_true", help="overwrite an existing filesystem/partition table")
    q.add_argument("--backup", action="store_true", help="copy image.bak before the first write")
    q.set_defaults(func=_cmd_mkfs)

    q = sub.add_parser("mkdir", help="create a directory")
    q.add_argument("image")
    q.add_argument("path")
    q.add_argument("--partition", type=int, default=None)
    q.add_argument("--mode", type=lambda s: int(s, 8), default=0o755)
    q.add_argument("--backup", action="store_true")
    q.set_defaults(func=_cmd_mkdir)

    args = p.parse_args(argv)
    try:
        args.func(args)
    except Exception as e:
        print(f"qemu-fs: error: {e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
