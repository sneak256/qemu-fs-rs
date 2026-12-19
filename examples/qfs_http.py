#!/usr/bin/env python3
"""Serve the contents of a disk image over HTTP (read-only).

Like ``python -m http.server``, but the directory tree comes from inside a
disk image opened with qemu-fs: raw, qcow2, vmdk, vhdx, Android sparse ...
with ext4, FAT, NTFS, EROFS or SquashFS inside. Android super images can
be browsed by selecting a logical partition with --super-partition NAME.

Usage:
    python3 examples/qfs_http.py disk.qcow2
    python3 examples/qfs_http.py disk.qcow2 --port 8000 --bind 0.0.0.0
    python3 examples/qfs_http.py dual.img --partition 2
    python3 examples/qfs_http.py super.img --super-partition system_a

Then open http://<this-machine>:8000/ from another machine on the LAN.

The server is read-only (GET/HEAD only), follows symlinks inside the image
itself, never touches host paths, and has no authentication — anyone who can
reach the port can browse and download the image's files.
"""
from __future__ import annotations

import argparse
import html
import http.server
import mimetypes
import os
import posixpath
import socket
import sys
import threading
from urllib.parse import quote, unquote, urlsplit

try:
    import qemu_fs
except ImportError:  # pragma: no cover
    sys.exit("qemu-fs is not installed: pip install qemu-fs")

CHUNK = 256 * 1024

# A qemu_fs.Filesystem is not documented as safe for concurrent use, so all
# reads are serialised.  Fine for a LAN file browser; a slow download blocks
# other requests until its last chunk has been handed to the socket.
_LOCK = threading.Lock()

_CSS = """
:root { color-scheme: light dark; }
body { font: 15px/1.55 system-ui, -apple-system, "Segoe UI", Roboto, sans-serif;
       margin: 2rem auto; max-width: 980px; padding: 0 1rem; }
h1 { font-size: 1.35rem; margin: 0 0 .2rem; }
.meta { color: #6b7280; margin: 0 0 1rem; font-size: .9rem; }
nav.crumbs { margin: 0 0 1rem; }
nav.crumbs a { text-decoration: none; }
table { width: 100%; border-collapse: collapse; }
th, td { text-align: left; padding: .35rem .5rem; border-bottom: 1px solid #8884; }
th { font-weight: 600; color: #6b7280; font-size: .85rem; }
td.size, th.size { text-align: right; white-space: nowrap; }
td.time { white-space: nowrap; color: #6b7280; font-size: .9rem; }
tr:hover td { background: #8881; }
a { color: #2563eb; }
@media (prefers-color-scheme: dark) { a { color: #8ab4f8; } }
footer { margin-top: 2rem; color: #6b7280; font-size: .8rem; }
"""


def _human(n: int) -> str:
    if n < 1024:
        return f"{n} B"
    v = float(n)
    for unit in ("KiB", "MiB", "GiB", "TiB", "PiB"):
        v /= 1024.0
        if v < 1024 or unit == "PiB":
            return f"{v:.1f} {unit}"
    return f"{n} B"


def _clean_path(raw: str) -> str:
    """Turn a request target into an absolute path inside the image.

    Raises ValueError for NUL bytes or ``..`` that would climb above ``/``.
    """
    p = unquote(urlsplit(raw).path)
    if "\x00" in p:
        raise ValueError("NUL byte in path")
    out = []
    for seg in p.split("/"):
        if seg in ("", "."):
            continue
        if seg == "..":
            if not out:
                raise ValueError("path escapes the image root")
            out.pop()
        else:
            out.append(seg)
    return "/" + "/".join(out)


def _url(path: str) -> str:
    return "/" + "/".join(quote(seg, safe="") for seg in path.split("/") if seg)


def _page(title: str, body: str) -> str:
    return (
        "<!doctype html>\n<html><head><meta charset=\"utf-8\">"
        "<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">"
        f"<title>{html.escape(title)}</title><style>{_CSS}</style></head>"
        f"<body>{body}</body></html>"
    )


def _parse_range(value: str, size: int):
    """Parse a single ``bytes=`` range.

    Returns (start, end), None for an unsatisfiable range, or False when the
    header should be ignored and the whole file served with 200.
    """
    if not value.startswith("bytes=") or "," in value:
        return False
    spec = value[6:].strip()
    if "-" not in spec:
        return False
    a, b = spec.split("-", 1)
    try:
        if a == "":
            if b == "":
                return None
            n = int(b)
            if n <= 0 or size == 0:
                return None
            start, end = max(0, size - n), size - 1
        else:
            start = int(a)
            end = int(b) if b else size - 1
            if start >= size or end < start:
                return None
            end = min(end, size - 1)
    except ValueError:
        return None
    return start, end


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server_version = "qemu-fs-http/" + qemu_fs.version()
    sys_version = ""

    # -- plumbing ---------------------------------------------------------

    def do_GET(self):
        self._handle(head=False)

    def do_HEAD(self):
        self._handle(head=True)

    def _send_html(self, code: int, text: str, head: bool = False):
        data = text.encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(data)))
        self.send_header("X-Content-Type-Options", "nosniff")
        self.end_headers()
        if not head:
            self.wfile.write(data)

    def _html_error(self, code: int, msg: str, head: bool = False):
        phrase = self.responses.get(code, ("Error",))[0]
        body = (
            f"<h1>{code} {html.escape(phrase)}</h1>"
            f"<p>{html.escape(msg)}</p>"
            "<p><a href=\"/\">Back to /</a></p>"
        )
        self._send_html(code, _page(f"{code} {phrase}", body), head)

    def _header(self) -> str:
        srv = self.server
        return (
            f"<h1>{html.escape(srv.title)}</h1>"
            f"<p class=\"meta\">{html.escape(srv.image_name)} &middot; "
            f"{html.escape(srv.image_format)} &middot; {html.escape(srv.fs_kind)} "
            "&middot; read-only</p>"
        )

    def _footer(self) -> str:
        return (
            f"<footer>qemu-fs {html.escape(qemu_fs.version())} &middot; "
            "read-only view of the image, symlinks resolved inside the image</footer>"
        )

    # -- request handling -------------------------------------------------

    def _handle(self, head: bool):
        try:
            path = _clean_path(self.path)
        except ValueError as ex:
            self._html_error(400, str(ex), head)
            return

        fs = self.server.fs
        try:
            with _LOCK:
                st = fs.stat(path, follow=True)
        except Exception as ex:
            msg = str(ex)
            if "not found" in msg.lower() or "no such" in msg.lower():
                self._html_error(404, f"Not found: {path}", head)
            else:
                self._html_error(500, msg, head)
            return

        try:
            if st.is_dir:
                self._send_listing(st, head)
            else:
                self._send_file(st, head)
        except (BrokenPipeError, ConnectionResetError):
            self.close_connection = True

    def _send_listing(self, st, head: bool):
        resolved = st.path or "/"
        with _LOCK:
            entries = list(self.server.fs.list(resolved))
        entries.sort(key=lambda e: (not e.is_dir, e.name.lower()))

        crumbs = ['<a href="/">/</a>']
        acc = ""
        for seg in resolved.split("/"):
            if not seg:
                continue
            acc += "/" + seg
            crumbs.append(f'<a href="{_url(acc)}">{html.escape(seg)}</a>')
        crumb_html = " / ".join(crumbs)

        rows = []
        if resolved != "/":
            parent = posixpath.dirname(resolved) or "/"
            rows.append(
                f'<tr><td><a href="{_url(parent)}">../</a></td>'
                '<td class="size"></td><td class="time"></td></tr>'
            )
        for e in entries:
            child = posixpath.join(resolved, e.name) if resolved != "/" else "/" + e.name
            href = _url(child)
            label = html.escape(e.name)
            if e.is_dir:
                icon, shown, size = "&#128193;", label + "/", ""
            elif e.is_symlink:
                icon = "&#128279;"
                target = e.link_target if e.link_target is not None else ""
                shown = label + (f' &rarr; <span class="meta">{html.escape(target)}</span>' if target else "")
                size = _human(e.size)
            else:
                icon, shown, size = "&#128196;", label, _human(e.size)
            rows.append(
                f'<tr><td>{icon} <a href="{href}">{shown}</a></td>'
                f'<td class="size">{size}</td>'
                f'<td class="time">{html.escape(e.mtime or "")}</td></tr>'
            )
        if not entries and resolved == "/":
            rows.append('<tr><td colspan="3">(empty)</td></tr>')

        body = (
            f"{self._header()}"
            f"<nav class=\"crumbs\">{crumb_html}</nav>"
            "<table><thead><tr><th>Name</th><th class=\"size\">Size</th>"
            "<th>Modified</th></tr></thead><tbody>"
            + "".join(rows)
            + "</tbody></table>"
            + self._footer()
        )
        self._send_html(200, _page(f"{resolved} - {self.server.title}", body), head)

    def _send_file(self, st, head: bool):
        size = st.size
        name = st.name
        ctype = mimetypes.guess_type(name)[0] or "application/octet-stream"

        start, end, status = 0, size - 1, 200
        rng = self.headers.get("Range")
        if rng:
            parsed = _parse_range(rng, size)
            if parsed is None:
                self.send_response(416)
                self.send_header("Content-Range", f"bytes */{size}")
                self.send_header("Content-Length", "0")
                self.end_headers()
                return
            if parsed is not False and size > 0:
                start, end = parsed
                status = 206

        length = end - start + 1 if size > 0 else 0
        self.send_response(status)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(length))
        self.send_header("Accept-Ranges", "bytes")
        if status == 206:
            self.send_header("Content-Range", f"bytes {start}-{end}/{size}")
        self.send_header("Content-Disposition", "inline; filename*=UTF-8''" + quote(name))
        self.send_header("X-Content-Type-Options", "nosniff")
        self.end_headers()
        if head or length == 0:
            return

        remaining = length
        try:
            with _LOCK:
                f = self.server.fs.open(st.path)
                try:
                    f.seek(start)
                    while remaining > 0:
                        chunk = f.read(min(CHUNK, remaining))
                        if not chunk:
                            break
                        self.wfile.write(chunk)
                        remaining -= len(chunk)
                finally:
                    f.close()
        except (BrokenPipeError, ConnectionResetError):
            self.close_connection = True


class _Server(http.server.ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True


def _lan_ip():
    """Best-effort local address used to reach the internet (no packet sent)."""
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    try:
        s.connect(("10.255.255.255", 1))
        return s.getsockname()[0]
    except OSError:
        return None
    finally:
        s.close()


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(
        prog="qfs_http.py",
        description="Serve a disk image's files over HTTP (read-only), "
                    "like `python -m http.server` for the contents of the image.",
    )
    ap.add_argument("image", help="disk image: raw, qcow2, vmdk, vhdx, ...")
    ap.add_argument("-p", "--port", type=int, default=8000,
                    help="port to listen on (default: 8000)")
    ap.add_argument("-b", "--bind", default="0.0.0.0",
                    help="address to bind (default: 0.0.0.0, all IPv4 interfaces)")
    ap.add_argument("--partition", type=int, default=None, metavar="N",
                    help="1-based partition number to serve (needed when the "
                         "image has several filesystems)")
    ap.add_argument("--super-partition", default=None, metavar="NAME",
                    help="Android super logical partition to serve, e.g. system_a")
    ap.add_argument("--super-slot", type=int, default=None, metavar="N",
                    help="Android super metadata slot (0 or 1)")
    ap.add_argument("--allow-backing", action="store_true",
                    help="allow qcow2 backing chains")
    ap.add_argument("--title", default=None,
                    help="page heading (default: the image file name)")
    args = ap.parse_args(argv)

    try:
        img = qemu_fs.open(args.image, allow_backing=args.allow_backing)
    except Exception as ex:
        print(f"qfs_http: cannot open {args.image}: {ex}", file=sys.stderr)
        return 2

    if args.partition is not None and args.super_partition is not None:
        print("qfs_http: --partition and --super-partition cannot be combined", file=sys.stderr)
        return 2

    try:
        if args.partition is not None or args.super_partition is not None or args.super_slot is not None:
            fs = img.filesystem(
                partition=args.partition,
                super_partition=args.super_partition,
                super_slot=args.super_slot,
            )
        else:
            fs = img.filesystem()
    except Exception as ex:
        print(f"qfs_http: cannot open a filesystem: {ex}", file=sys.stderr)
        try:
            parts = img.partitions()
        except Exception:
            parts = []
        candidates = []
        for p in parts:
            try:
                f2 = img.filesystem(partition=p.index)
                candidates.append(f"  --partition {p.index}   {p.kind:<12} {f2.kind_name}")
            except Exception:
                pass
        try:
            sps = img.super_partitions(slot=args.super_slot)
        except Exception:
            sps = []
        slot_note = "" if args.super_slot is None else f" --super-slot {args.super_slot}"
        for sp in sps:
            if not sp.available:
                continue
            try:
                f2 = sp.filesystem()
                candidates.append(
                    f"  --super-partition {sp.name}{slot_note}   super:{sp.group:<12} {f2.kind_name}"
                )
            except Exception:
                pass
        if candidates:
            print("available filesystems:", file=sys.stderr)
            print("\n".join(candidates), file=sys.stderr)
        return 2

    try:
        srv = _Server((args.bind, args.port), Handler)
    except OSError as ex:
        print(f"qfs_http: cannot listen on {args.bind}:{args.port}: {ex}", file=sys.stderr)
        return 2

    srv.fs = fs
    srv.image_name = os.path.basename(args.image)
    srv.image_format = img.format
    srv.fs_kind = fs.kind_name
    srv.title = args.title or os.path.basename(args.image)

    print(f"qemu-fs {qemu_fs.version()}: serving {args.image} "
          f"({img.format}, {fs.kind_name}) read-only")
    if args.bind in ("0.0.0.0", ""):
        print(f"  local:  http://127.0.0.1:{args.port}/")
        ip = _lan_ip()
        if ip:
            print(f"  lan:    http://{ip}:{args.port}/")
    else:
        print(f"  url:    http://{args.bind}:{args.port}/")
    print("No authentication: anyone who can reach this port can browse and "
          "download the image's files. Ctrl+C to stop.")
    sys.stdout.flush()
    try:
        srv.serve_forever()
    except KeyboardInterrupt:
        print()
    finally:
        srv.server_close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())