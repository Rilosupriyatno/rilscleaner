"""Draw the RilsCleaner app icon — run: python3 assets/make_icon.py
A white broom sweeping on a teal -> violet tile, with three sparkles.
Writes icon.png (1024), icon-256.png (Linux icon theme) and icon.ico (16-256)."""
from pathlib import Path

from PIL import Image, ImageDraw, ImageFilter

S = 4096  # supersample, scaled down to 1024 at the end
u = S / 1024
OUT = Path(__file__).resolve().parent

TEAL, VIOLET = (45, 212, 191), (139, 92, 246)  # same accents as the app
WHITE = (255, 255, 255, 255)

# macOS tile: 824px rounded square inside 1024 canvas, radius ~185
box = (100 * u, 100 * u, S - 100 * u, S - 100 * u)
rad = 185 * u

# diagonal gradient, teal top-left to violet bottom-right
ramp = Image.new("RGB", (2, 2))
mid = tuple((a + b) // 2 for a, b in zip(TEAL, VIOLET))
ramp.putdata([TEAL, mid, mid, VIOLET])
# the full teal..violet range spans the tile (10%..90% of the canvas)
ramp = ramp.resize((S, S), Image.BILINEAR, box=(0.375, 0.375, 1.625, 1.625))
mask = Image.new("L", (S, S), 0)
ImageDraw.Draw(mask).rounded_rectangle(box, rad, fill=255)

img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
shadow = Image.new("RGBA", (S, S), (0, 0, 0, 0))
ImageDraw.Draw(shadow).rounded_rectangle(
    (box[0], box[1] + 15 * u, box[2], box[3] + 15 * u), rad, fill=(0, 0, 0, 110)
)
img.alpha_composite(shadow.filter(ImageFilter.GaussianBlur(18 * u)))
img.paste(ramp, (0, 0), mask)
d = ImageDraw.Draw(img)

# The broom is drawn along its own axis: `t` runs from the handle tip towards
# the bristles, `s` sideways.
TIP = (735, 255)
AXIS = (-0.7071, 0.7071)


def at(t, s=0):
    x = TIP[0] + AXIS[0] * t - AXIS[1] * s
    y = TIP[1] + AXIS[1] * t + AXIS[0] * s
    return (x * u, y * u)


def dot(p, width, color):
    r = width * u / 2
    d.ellipse((p[0] - r, p[1] - r, p[0] + r, p[1] + r), fill=color)


def line(p0, p1, width, color):
    d.line([p0, p1], fill=color, width=int(width * u))
    dot(p0, width, color)
    dot(p1, width, color)


# handle
line(at(0), at(290), 58, WHITE)
# ferrule
line(at(318, -75), at(318, 75), 66, WHITE)
# bristles: a flared fan with a curved hem
hem = [at(545 + 40 * (1 - (s / 190) ** 2), s) for s in range(190, -191, -10)]
d.polygon([at(358, -100), at(358, 100), *hem], fill=WHITE)
# grooves between the bristle bundles: show the tile through, so where they run
# past the hem they are invisible
grooves = Image.new("L", (S, S), 0)
g = ImageDraw.Draw(grooves)
for k in (-52, 0, 52):
    g.line([at(455, k), at(620, k * 1.8)], fill=255, width=int(18 * u))
    x, y = at(455, k)
    g.ellipse((x - 9 * u, y - 9 * u, x + 9 * u, y + 9 * u), fill=255)
img.paste(ramp, (0, 0), grooves)
d = ImageDraw.Draw(img)


def sparkle(cx, cy, r):
    """Four-point star with concave sides."""
    points = []
    corners = [(0, -1), (1, 0), (0, 1), (-1, 0)]
    for i, (x0, y0) in enumerate(corners):
        x1, y1 = corners[(i + 1) % 4]
        for k in range(24):
            t = k / 24
            # quadratic bezier pulled towards the centre
            a, b = (1 - t) ** 2, t ** 2
            c = 2 * t * (1 - t) * 0.16
            points.append(
                ((cx + r * (a * x0 + b * x1 + c * (x0 + x1))) * u,
                 (cy + r * (a * y0 + b * y1 + c * (y0 + y1))) * u)
            )
    d.polygon(points, fill=WHITE)


sparkle(330, 330, 112)
sparkle(500, 220, 58)
sparkle(735, 690, 78)

icon = img.resize((1024, 1024), Image.LANCZOS)
icon.save(OUT / "icon.png")
small = icon.resize((256, 256), Image.LANCZOS)
small.save(OUT / "icon-256.png")
icon.save(OUT / "icon.ico", sizes=[(n, n) for n in (16, 24, 32, 48, 64, 128, 256)])
print("icon.png, icon-256.png, icon.ico ->", OUT)
