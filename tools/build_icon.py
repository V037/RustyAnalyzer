"""Draws the app icon: a chip with a frame-time line and one red stutter spike.

Every size is drawn on its own, so small ones get thicker lines and fewer pins.
Run: python tools/build_icon.py   (needs Pillow)
"""
from pathlib import Path

from PIL import Image, ImageDraw, ImageFilter

OUT = Path(__file__).resolve().parent.parent / "assets"
SIZES = [16, 20, 24, 32, 40, 48, 64, 96, 128, 256]
BODY, EDGE, PIN, LINE, RED = "#101722", "#36C5D6", "#2A93A1", "#5FE3F2", "#FF5A50"


def draw(size):
    k = max(1, 2048 // size)  # draw large, then shrink
    n = size * k
    u = n / 256
    tiny, small = size <= 24, size <= 48
    im = Image.new("RGBA", (n, n))
    d = ImageDraw.Draw(im)

    m = (22 if tiny else 30) * u  # chip edge
    edge = (20 if tiny else 15 if small else 11) * u
    pins = [80, 176] if tiny else [80, 128, 176]
    pw = (26 if tiny else 24 if small else 20) * u
    for c in pins:
        c *= u
        for box in ((c - pw / 2, 0, c + pw / 2, n - 1), (0, c - pw / 2, n - 1, c + pw / 2)):
            d.rounded_rectangle(box, 5 * u, fill=PIN)
    d.rounded_rectangle((m, m, n - m, n - m), 40 * u, fill=EDGE)
    d.rounded_rectangle((m + edge, m + edge, n - m - edge, n - m - edge), 40 * u - edge, fill=BODY)

    # Frame-time line: flat, one spike, flat.
    w = (24 if tiny else 18 if small else 14) * u
    base, peak = 172, 92
    pts = [(58, base), (102, base), (130, peak), (158, base), (198, base)]
    pts = [(x * u, y * u) for x, y in pts]

    def line(dr, color, width):
        dr.line(pts, fill=color, width=round(width), joint="curve")
        for x, y in (pts[0], pts[-1]):
            dr.ellipse((x - width / 2, y - width / 2, x + width / 2, y + width / 2), fill=color)

    r = (24 if tiny else 21 if small else 18) * u
    px, py = pts[2]
    dot = (px - r, py - r, px + r, py + r)
    if not small:
        glow = Image.new("RGBA", (n, n))
        g = ImageDraw.Draw(glow)
        line(g, EDGE + "90", w * 1.6)
        g.ellipse((px - r * 1.5, py - r * 1.5, px + r * 1.5, py + r * 1.5), fill=RED + "B0")
        # Blur at a quarter of the size: same look, much faster.
        glow = glow.resize((n // 4, n // 4)).filter(ImageFilter.GaussianBlur(9 * u / 4)).resize((n, n))
        im.alpha_composite(glow)
        d = ImageDraw.Draw(im)
    line(d, LINE, w)
    d.ellipse(dot, fill=RED)
    return im.resize((size, size), Image.LANCZOS)


if __name__ == "__main__":
    OUT.mkdir(exist_ok=True)
    ims = [draw(s) for s in SIZES]
    ims[-1].save(OUT / "icon.png", optimize=True)
    ims[-1].save(OUT / "icon.ico", sizes=[(s, s) for s in SIZES], append_images=ims[:-1])
    print("wrote", OUT / "icon.ico", (OUT / "icon.ico").stat().st_size, "bytes")
