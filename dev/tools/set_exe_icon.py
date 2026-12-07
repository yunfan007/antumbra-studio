#!/usr/bin/env python3
"""Write the Dfrisc IDE icon into a Windows PE executable.

The executable is patched in place, so close it first.  We write one
RT_GROUP_ICON (id 1) plus the individual RT_ICON images.  This keeps the
build offline and avoids pulling a resource-compiler crate.
"""
from __future__ import annotations

import ctypes
import struct
import sys
from ctypes import wintypes
from pathlib import Path

RT_ICON = 3
RT_GROUP_ICON = 14
LANG_EN_US = 0x0409


def read_ico(path: Path) -> list[tuple[bytes, tuple[int, int, int, int, int, int]]]:
    data = path.read_bytes()
    reserved, kind, count = struct.unpack_from("<HHH", data, 0)
    if reserved != 0 or kind != 1:
        raise ValueError("not a Windows ICO file")
    images = []
    for i in range(count):
        off = 6 + i * 16
        w, h, colors, _, planes, bit_count, size, image_off = struct.unpack_from(
            "<BBBBHHII", data, off
        )
        image = data[image_off : image_off + size]
        images.append((image, (w, h, colors, 0, planes, bit_count)))
    return images


def patch(exe: Path, ico: Path) -> None:
    images = read_ico(ico)
    if not images:
        raise ValueError("ICO has no images")

    k32 = ctypes.WinDLL("kernel32", use_last_error=True)
    k32.BeginUpdateResourceW.argtypes = [wintypes.LPCWSTR, wintypes.BOOL]
    k32.BeginUpdateResourceW.restype = wintypes.HANDLE
    k32.UpdateResourceW.argtypes = [
        wintypes.HANDLE,
        ctypes.c_void_p,
        ctypes.c_void_p,
        wintypes.WORD,
        ctypes.c_void_p,
        wintypes.DWORD,
    ]
    k32.UpdateResourceW.restype = wintypes.BOOL
    k32.EndUpdateResourceW.argtypes = [wintypes.HANDLE, wintypes.BOOL]
    k32.EndUpdateResourceW.restype = wintypes.BOOL

    handle = k32.BeginUpdateResourceW(str(exe), False)
    if not handle:
        raise OSError(ctypes.get_last_error(), "BeginUpdateResource failed")

    try:
        for index, (image, _) in enumerate(images, start=1):
            ptr = ctypes.c_char_p(image)
            if not k32.UpdateResourceW(
                handle, RT_ICON, index, LANG_EN_US, ptr, len(image)
            ):
                raise OSError(ctypes.get_last_error(), "UpdateResource RT_ICON failed")

        group = struct.pack("<HHH", 0, 1, len(images))
        for index, (_, meta) in enumerate(images, start=1):
            w, h, colors, reserved, planes, bit_count = meta
            size = len(images[index - 1][0])
            group += struct.pack(
                "<BBBBHHIH", w, h, colors, reserved, planes, bit_count, size, index
            )
        ptr = ctypes.c_char_p(group)
        if not k32.UpdateResourceW(
            handle, RT_GROUP_ICON, 1, LANG_EN_US, ptr, len(group)
        ):
            raise OSError(ctypes.get_last_error(), "UpdateResource RT_GROUP_ICON failed")
    except Exception:
        k32.EndUpdateResourceW(handle, True)
        raise

    if not k32.EndUpdateResourceW(handle, False):
        raise OSError(ctypes.get_last_error(), "EndUpdateResource failed")


if __name__ == "__main__":
    if len(sys.argv) != 3:
        raise SystemExit("usage: set_exe_icon.py <exe> <ico>")
    patch(Path(sys.argv[1]), Path(sys.argv[2]))
    print(f"icon written: {sys.argv[1]}")
