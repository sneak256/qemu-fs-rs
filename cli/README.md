# qemu-fs-cli

Command line front-end for [`qemu-fs`](https://pypi.org/project/qemu-fs/): browse and edit disk images
(qcow2, raw, vmdk, vhdx) and the ext4 / FAT / NTFS / EROFS / SquashFS filesystems inside them — no root,
no mount, no FUSE.

```bash
pip install qemu-fs-cli
qemu-fs --help
qemu-fs ls disk.qcow2 /etc
qemu-fs cat disk.qcow2:/etc/hostname
```

This package depends on `qemu-fs` and installs the `qemu-fs` command (also available as
`python -m qemu_fs_cli`). The library itself ships no console script.

Full documentation: https://github.com/sneak256/qemu-fs-rs
