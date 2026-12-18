"""The CLI moved out of the library into the separate ``qemu-fs-cli`` package."""
import sys


def _main():
    sys.stderr.write(
        "qemu-fs: the command line front-end is no longer bundled with the qemu-fs library.\n"
        "Install it separately:  pip install qemu-fs-cli\n"
        "Then run:               qemu-fs --help\n"
        "                        qemu-fs-cli --help\n"
        "                        python -m qemu_fs_cli --help   (module name uses underscores)\n"
    )
    return 1


if __name__ == "__main__":
    sys.exit(_main())
