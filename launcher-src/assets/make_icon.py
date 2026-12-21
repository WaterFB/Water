"""Make Water icons from the source art with transparent rounded corners.

The source art is a dark rounded square on a near-white background (RGB, no
alpha). Windows showed the white corners as a white box. This script builds a
clean anti-aliased rounded-square alpha mask and writes:
  assets/water-icon.png        (1024, RGBA, transparent corners)
  launcher/src-tauri/icons/icon.png   (256)
  launcher/src-tauri/icons/icon.ico   (16, 24, 32, 48, 64, 128, 256)
"""
from PIL import Image
import math
import os

here = os.path.dirname(os.path.abspath(__file__))
root = os.path.dirname(here)
src = Image.open(os.path.join(here, "water-icon-source.png")).convert("RGB")
w, h = src.size
px = src.load()

# Bounding box of the rounded dark square (pixels that are not near white).
def is_white(p):
    return p[0] >= 235 and p[1] >= 235 and p[2] >= 235

xs, ys = [], []
for y in range(h):
    for x in range(w):
        if not is_white(px[x, y]):
            xs.append(x)
            ys.append(y)
x0, y0, x1, y1 = min(xs), min(ys), max(xs), max(ys)
print("bbox", x0, y0, x1, y1)

# Inset 2 px so the old white-blended edge is cut off completely.
x0, y0, x1, y1 = x0 + 2.0, y0 + 2.0, x1 - 2.0, y1 - 2.0
R = 195.0
cx0, cy0, cx1, cy1 = x0 + R, y0 + R, x1 - R, y1 - R
navy = (14, 15, 34)

def dist(x, y):
    """Signed distance to the rounded square (negative inside) and outward normal."""
    qx = min(max(x, cx0), cx1)
    qy = min(max(y, cy0), cy1)
    dx, dy = x - qx, y - qy
    length = math.hypot(dx, dy)
    if length > 0.0:
        return length - R, dx / length, dy / length
    # Straight border: nearest side.
    sides = [(x - x0, -1.0, 0.0), (x1 - x, 1.0, 0.0), (y - y0, 0.0, -1.0), (y1 - y, 0.0, 1.0)]
    d, nx, ny = min(sides)
    return -d, nx, ny

out = Image.new("RGBA", (w, h), (navy[0], navy[1], navy[2], 0))
op = out.load()
for y in range(h):
    for x in range(w):
        d, nx, ny = dist(x + 0.5, y + 0.5)
        if d < -8.0:
            p = px[x, y]
            op[x, y] = (p[0], p[1], p[2], 255)
        elif d < 8.0:
            # Edge band: alpha from whiteness (the art sits on white), then
            # remove the white matte so no light rim stays on dark tiles.
            p = px[x, y]
            l = (p[0] + p[1] + p[2]) / 3.0
            a = max(0.0, min(1.0, (250.0 - l) / (250.0 - 34.0)))
            if a <= 0.02:
                op[x, y] = (navy[0], navy[1], navy[2], 0)
            else:
                rgb = [max(0, min(255, round((c - 255.0 * (1.0 - a)) / a))) for c in p]
                op[x, y] = (rgb[0], rgb[1], rgb[2], round(a * 255))

out.save(os.path.join(here, "water-icon.png"))

def resized(size):
    base = out.copy()
    bp = base.load()
    for yy in range(h):
        for xx in range(w):
            if bp[xx, yy][3] == 0:
                bp[xx, yy] = (navy[0], navy[1], navy[2], 0)
    return base.resize((size, size), Image.LANCZOS)

icons = os.path.join(root, "launcher", "src-tauri", "icons")
os.makedirs(icons, exist_ok=True)
resized(256).save(os.path.join(icons, "icon.png"))
sizes = [256, 128, 64, 48, 32, 24, 16]
frames = [resized(s) for s in sizes]
frames[0].save(os.path.join(icons, "icon.ico"), format="ICO",
               sizes=[(s, s) for s in sizes], append_images=frames[1:])

# Preview on a dark tile and a light tile.
prev = Image.new("RGB", (512, 256), (240, 240, 240))
small = resized(256)
for bx, bg in ((0, (22, 24, 34)), (256, (245, 245, 245))):
    tile = Image.new("RGB", (256, 256), bg)
    tile.paste(small, (0, 0), small)
    prev.paste(tile, (bx, 0))
prev.save(os.path.join(here, "water-icon-preview.jpg"), quality=88)
print("done")
