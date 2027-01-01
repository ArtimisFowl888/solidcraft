"""WindCAD's mark: an isometric block with three wind streaks. Original artwork for this fork.

The polygons and colours here are the one source for the app icon (.ico), the SVG and the
Rust drawing code that brand.py writes in.
"""

SLOPE = 0.578  # the streaks run along the block's isometric edges


def _inset(points, k=0.955):
    """Shrink a face towards its middle, leaving a thin see-through seam between faces."""
    cx = sum(p[0] for p in points) / len(points)
    cy = sum(p[1] for p in points) / len(points)
    return [(round(cx + (x - cx) * k, 1), round(cy + (y - cy) * k, 1)) for x, y in points]


def _streak(x0, y_right, x1=290.0, height=62.0):
    y_left = round(y_right - SLOPE * (x1 - x0), 1)
    return [(x0, y_left), (x1, y_right), (x1, y_right + height), (x0, round(y_left + height, 1))]


# (outline, start colour, end colour). All outlines are convex and clockwise on screen.
FACES = [
    (_inset([(620, 172), (914, 342), (620, 512), (326, 342)]), (86, 200, 224), (40, 166, 198)),
    (_inset([(620, 512), (914, 342), (914, 682), (620, 852)]), (0, 90, 119), (0, 68, 92)),
    (_inset([(326, 342), (620, 512), (620, 852), (326, 682)]), (0, 134, 174), (0, 103, 136)),
    (_streak(150, 385), (254, 209, 65), (248, 196, 38)),
    (_streak(60, 495), (254, 209, 65), (248, 196, 38)),
    (_streak(170, 605), (254, 209, 65), (248, 196, 38)),
]

_XS = [x for face, _, _ in FACES for x, _ in face]
_YS = [y for face, _, _ in FACES for _, y in face]
LEFT, RIGHT, TOP, BOTTOM = min(_XS), max(_XS), min(_YS), max(_YS)
CENTRE = (round((LEFT + RIGHT) / 2, 1), round((TOP + BOTTOM) / 2, 1))
# A square around the mark (the mark is wider than it is tall).
SIDE = round(RIGHT - LEFT, 1)
BOUNDS = (LEFT, round(CENTRE[1] - SIDE / 2, 1), SIDE, SIDE)


def svg():
    """The mark as an SVG document."""
    defs, paths = [], []
    for i, (outline, a, b) in enumerate(FACES):
        ys = [y for _, y in outline]
        xs = [x for x, _ in outline]
        defs.append(
            f'<linearGradient id="w{i}" x1="{min(xs)}" y1="{min(ys)}" x2="{max(xs)}" y2="{max(ys)}" '
            f'gradientUnits="userSpaceOnUse"><stop offset="0" stop-color="#{bytes(a).hex()}"/>'
            f'<stop offset="1" stop-color="#{bytes(b).hex()}"/></linearGradient>'
        )
        d = "M" + " L".join(f"{x} {y}" for x, y in outline) + "Z"
        paths.append(f'<path fill="url(#w{i})" d="{d}"/>')
    x, y, w, h = BOUNDS
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="{x} {y} {w} {h}" width="{round(w)}" height="{round(h)}" '
        f'role="img"><title>WindCAD</title><defs>{"".join(defs)}</defs>{"".join(paths)}</svg>\n'
    )
