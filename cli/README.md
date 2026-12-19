# qemu-fs-cli

Command line front-end for [`qemu-fs`](https://pypi.org/project/qemu-fs/): browse and edit disk images
(qcow2, raw, vmdk, vhdx, Android sparse), the ext4 / FAT / NTFS / exFAT / EROFS / SquashFS / APFS filesystems,
Android super logical partitions and LVM2 logical volumes inside them — no root, no mount, no FUSE.

```bash
pip install qemu-fs-cli
qemu-fs --help
qemu-fs ls disk.qcow2 /etc
qemu-fs cat disk.qcow2:/etc/hostname
qemu-fs superls super.img --super-slot 0
qemu-fs --super-partition system_a cat super.img /system/build.prop
```

This package depends on `qemu-fs` and installs the `qemu-fs` command (also available as
`python -m qemu_fs_cli`). The library itself ships no console script.

Full documentation: https://github.com/sneak256/qemu-fs-rs
