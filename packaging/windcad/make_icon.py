"""Redraw windcad.ico from mark.py (needs Pillow). The .ico is committed; run this after a change."""

import pathlib
import sys

from PIL import Image, ImageDraw

sys.dont_write_bytecode = True
import mark  # noqa: E402

SIZES = [16, 20, 24, 32, 40, 48, 64, 128, 256]


def draw(size):
    n = size * 8
    x0, y0, side, _ = mark.BOUNDS
    scale = n / side
    image = Image.new("RGBA", (n, n), (0, 0, 0, 0))
    for outline, a, b in mark.FACES:
        points = [((x - x0) * scale, (y - y0) * scale) for x, y in outline]
        shape = Image.new("L", (n, n), 0)
        ImageDraw.Draw(shape).polygon(points, fill=255)
        top = min(p[1] for p in points)
        span = max(1.0, max(p[1] for p in points) - top)
        fill = Image.new("RGBA", (n, n))
        pen = ImageDraw.Draw(fill)
        for row in range(n):
            t = min(1.0, max(0.0, (row - top) / span))
            colour = tuple(round(p + (q - p) * t) for p, q in zip(a, b))
            pen.line([(0, row), (n, row)], fill=colour + (255,))
        image.paste(fill, (0, 0), shape)
    return image.resize((size, size), Image.LANCZOS)


if __name__ == "__main__":
    images = [draw(size) for size in SIZES]
    out = pathlib.Path(__file__).with_name("windcad.ico")
    images[-1].save(out, sizes=[(s, s) for s in SIZES], append_images=images[:-1])
    print(out, out.stat().st_size)
