#!/usr/bin/env python3
"""Render the Dfrisc Penumbra Studio language icon from SVG."""
from pathlib import Path

import fitz
from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parents[2]
ASSETS = ROOT / "assets"
SVG = ASSETS / "dfrisc-ide.svg"
SIZES = [1024, 512, 256, 128, 64, 48, 32, 16]


def main() -> None:
    doc = fitz.open(SVG)
    page = doc[0]
    pix = page.get_pixmap(matrix=fitz.Matrix(1024 / page.rect.width, 1024 / page.rect.height), alpha=True)
    pix.save(ASSETS / "dfrisc-ide-1024.png")
    img = Image.open(ASSETS / "dfrisc-ide-1024.png").convert("RGBA")

    mask = Image.new("L", (1024, 1024), 0)
    draw = ImageDraw.Draw(mask)
    draw.rounded_rectangle((42, 42, 981, 981), radius=218, fill=255)
    alpha = img.getchannel("A")
    img.putalpha(Image.composite(alpha, Image.new("L", img.size, 0), mask))

    for size in SIZES:
        if size == 1024:
            out = img
        else:
            out = img.resize((size, size), Image.LANCZOS)
        out.save(ASSETS / f"dfrisc-ide-{size}.png")

    (ASSETS / "dfrisc-ide-128.rgba").write_bytes(
        img.resize((128, 128), Image.LANCZOS).tobytes()
    )
    # Pillow writes a valid multi-image ICO with PNG-compressed frames.
    img.resize((256, 256), Image.LANCZOS).save(
        ASSETS / "dfrisc-ide.ico",
        sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)],
    )
    print("rendered", SVG)


if __name__ == "__main__":
    main()


