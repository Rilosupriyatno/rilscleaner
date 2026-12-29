"""Draw the RilsCleaner app icon — run: python3 assets/make_icon.py
A flat teal shield with a four-point sparkle cut out of it, on a dark navy tile.
Writes icon.png (1024), icon-256.png (Linux icon theme, in-app logo) and icon.ico (16-256)."""
from pathlib import Path

from PIL import Image, ImageDraw

S = 4096  # supersample, scaled down to 1024 at the end
u = S / 1024
OUT = Path(__file__).resolve().parent

NAVY, TEAL = (17, 20, 34, 255), (45, 212, 191, 255)

# macOS tile: 824px rounded square inside 1024 canvas, radius ~185
TILE = (100 * u, 100 * u, S - 100 * u, S - 100 * u)


def curve(p0, p1, p2, p3, steps=60):
    """Points of a cubic bezier, without the last one."""
    for i in range(steps):
        t = i / steps
        a, b, c, d = (1 - t) ** 3, 3 * t * (1 - t) ** 2, 3 * t * t * (1 - t), t ** 3
        yield tuple(a * w + b * x + c * y + d * z for w, x, y, z in zip(p0, p1, p2, p3))


def shield():
    """Right half from the top centre to the bottom tip, then mirrored."""
    right = [
        # the top edge dips from the centre peak and runs into a rounded shoulder
        *curve((512, 222), (580, 272), (650, 300), (722, 308)),
        *curve((722, 308), (742, 310), (754, 322), (754, 342)),
        *curve((754, 342), (762, 560), (690, 712), (512, 806)),
        (512, 806),
    ]
    left = [(1024 - x, y) for x, y in reversed(right)]
    return [(x * u, y * u) for x, y in right + left]


def sparkle(cx, cy, r, pinch=0.14):
    """Four-point star with concave sides."""
    tips = [(0, -r), (r, 0), (0, r), (-r, 0)]
    points = []
    for (x0, y0), (x1, y1) in zip(tips, tips[1:] + tips[:1]):
        middle = ((x0 + x1) * pinch, (y0 + y1) * pinch)
        points += curve((x0, y0), middle, middle, (x1, y1))
    return [((cx + x) * u, (cy + y) * u) for x, y in points]


img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
d = ImageDraw.Draw(img)
d.rounded_rectangle(TILE, 185 * u, fill=NAVY)
d.polygon(shield(), fill=TEAL)
d.polygon(sparkle(512, 502, 168), fill=NAVY)

icon = img.resize((1024, 1024), Image.LANCZOS)
icon.save(OUT / "icon.png", optimize=True)
icon.resize((256, 256), Image.LANCZOS).save(OUT / "icon-256.png", optimize=True)
icon.save(OUT / "icon.ico", sizes=[(n, n) for n in (16, 24, 32, 48, 64, 128, 256)])
print("icon.png, icon-256.png, icon.ico ->", OUT)
