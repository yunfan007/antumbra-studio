"""由 assets/penumbra-original.png 生成 IDE 新图标资源。

输出（assets/）：
  penumbra-<size>.png   16/24/32/48/64/128/256/512/1024，透明底
  penumbra-128.rgba     128x128 原始 RGBA（egui IconData 与界面内品牌纹理）
  penumbra.ico          多尺寸 ICO（Windows 标题栏 / 任务栏）

去背景只做“从四角漫水的连通白底清除”，不做全局抠白，
以免吃掉标识右侧的银色面。用法：python dev/tools/make_penumbra_icon.py
"""

from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parents[2]
SRC = ROOT / "assets" / "penumbra-original.png"
OUT = ROOT / "assets"
SIZES = [16, 24, 32, 48, 64, 128, 256, 512, 1024]
KEY = (255, 0, 255)

img = Image.open(SRC).convert("RGBA")
rgb = img.convert("RGB")
w, h = rgb.size
corners = [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)]
for seed in corners:
    r, g, b = rgb.getpixel(seed)
    if min(r, g, b) >= 225:
        ImageDraw.floodfill(rgb, seed, KEY, thresh=32)

arr = np.asarray(rgb).astype(np.int16)
bg = (arr[:, :, 0] == KEY[0]) & (arr[:, :, 1] == KEY[1]) & (arr[:, :, 2] == KEY[2])
alpha = np.array(img.getchannel("A"), dtype=np.uint8)
alpha[bg] = 0
img.putalpha(Image.fromarray(alpha))

bbox = img.getbbox()
img = img.crop(bbox)
cw, ch = img.size
side = max(cw, ch)
canvas = Image.new("RGBA", (side, side), (0, 0, 0, 0))
canvas.paste(img, ((side - cw) // 2, (side - ch) // 2))

OUT.mkdir(exist_ok=True)
for size in SIZES:
    pad = max(1, int(size * 0.04))
    tile = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    tile.paste(canvas.resize((size - pad * 2, size - pad * 2), Image.LANCZOS), (pad, pad))
    tile.save(OUT / f"penumbra-{size}.png")
    if size == 128:
        (OUT / "penumbra-128.rgba").write_bytes(tile.tobytes())

canvas.resize((256, 256), Image.LANCZOS).save(
    OUT / "penumbra.ico",
    sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)],
)
print("generated:", OUT)


