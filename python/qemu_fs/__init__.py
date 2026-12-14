"""qemu-fs: QEMU disk image and filesystem access.

The compiled extension lives next to this file as ``qemu_fs.<abi>.so`` and
provides the ``open``, ``probe`` and class definitions re-exported here.
"""
from .qemu_fs import *  # noqa: F401,F403
