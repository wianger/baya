"""Generate Collie's artwork from one geometry: a border collie in profile.

Collie works beside herdr, so it is drawn as herdr's own mark is: the same
side view facing left, the same two colours, one charcoal mass on a cream
tile that crops it, details carved in as cream lines, and an eye that is a
terminal prompt. Where herdr's ram has a horn curl and `>-`, the collie has a
folded ear, a white blaze down its muzzle, the edge of its ruff and `>_`.
Run from the repository root:

    python branding/generate.py

It writes the SVGs in branding/ (the mark, and the launcher icon's layers
for review), the Android app's adaptive launcher icon (foreground,
monochrome for themed icons, background) and the notification icon
`ic_collie` of `:core`, as vector drawables. Only the standard library is
needed.
"""
from math import atan2, cos, hypot, pi, sin
from pathlib import Path

ROOT = Path(__file__).resolve().parent
ANDROID = ROOT.parent / "apps/android"
APP_RES = ANDROID / "app/src/main/res"
CORE_RES = ANDROID / "core/src/main/res"

# herdr's mark: its charcoal and its cream.
INK = "#303438"
CREAM = "#F4F1E9"

# On the 108-unit tile, facing left; the body runs off the right and bottom
# edges, which the tile's rounded corners crop. Absolute M/L/H/C only.
BODY = (
    # The nose, blunt and round; the bridge of the muzzle; the forehead.
    "M13.5 53C13.5 49.8 15.6 48 18.6 47.6"
    "L32 44.6C35.4 43.8 37.4 41.4 38.4 38C40 31.6 44.6 27 50.5 25.4"
    # The ear: pointed, its tip folded forward.
    "C53 21.6 56 17.6 59.6 14.6L53.4 15.6C52.2 15.8 51.8 14.4 52.8 13.8"
    "L63.6 7.6C65.4 6.6 67.4 7.4 67.9 9.4C69.8 16.2 71.8 23.2 72.8 30"
    # The back of the neck, out to the right edge.
    "C82 31 92 34.5 101 40C106 43 110 45 116 46.5L116 116L41 116"
    # The ruff, a thick mane down the front; under the jaw, back to the nose.
    "C37 108 35 99 35.6 90C36.2 82 38.4 76 41 71.4"
    "C37.4 66.2 31.6 62.8 25 61.4C20.6 60.4 16.8 59.6 15 57.6C14 56.4 13.5 54.8 13.5 53Z"
)
# Carved lines: (path, width). None of them touch, so the one-colour layers
# can cut every one out with an even-odd fill.
LINES = (
    # The white blaze down the muzzle.
    ("M38.6 42.6C37.4 45.4 35 47.2 31.6 48.2L22.4 50.8", 2.0),
    # The mouth.
    ("M17.6 56.6C21.6 57.6 26 58 30.4 57.6", 1.8),
    # The fold of the ear.
    ("M56.8 14.4C59.2 15.2 61.4 16.8 62.8 19.2", 1.6),
    # The ruff's edge, and the white collar round the neck.
    ("M48.6 63.6C55 66.4 60.2 72 62.6 79.6C65.4 88.6 64.6 99 62 116", 2.4),
    ("M66.4 76.4C73.6 71 82.4 68.6 92 68.6C100 68.6 108 70.4 116 73.4", 2.4),
)
# The eye: a prompt and its cursor.
EYE = ("M46.4 32.4L52.4 36.8L46.4 41.2", "M55.6 41.2H63.2")
EYE_WIDTH = 2.8

TILE_RADIUS = 24
# The launcher shows the central 72 units of the 108-unit icon: the whole
# tile is scaled onto them, so the launcher's mask crops the dog as the tile
# does. The tip of the ear and the nose then lie inside the 66-unit circle
# every launcher shape keeps.
LAUNCHER_SCALE = 72 / 108


# --- Geometry: carved lines as shapes, for layers that can only cut holes.

def parse(d: str):
    """M/L/H/C path data → a list of polylines (cubics flattened)."""
    tokens, i, cmd = [], 0, None
    import re

    for t in re.findall(r"[MLHCZ]|-?\d*\.?\d+", d):
        tokens.append(t)
    lines, point, current = [], None, []
    while i < len(tokens):
        t = tokens[i]
        if t.isalpha():
            cmd = t
            i += 1
            if cmd == "Z":
                continue
        if cmd == "M":
            point = (float(tokens[i]), float(tokens[i + 1]))
            i += 2
            if current:
                lines.append(current)
            current = [point]
            cmd = "L"
        elif cmd == "L":
            point = (float(tokens[i]), float(tokens[i + 1]))
            i += 2
            current.append(point)
        elif cmd == "H":
            point = (float(tokens[i]), point[1])
            i += 1
            current.append(point)
        elif cmd == "C":
            c1 = (float(tokens[i]), float(tokens[i + 1]))
            c2 = (float(tokens[i + 2]), float(tokens[i + 3]))
            end = (float(tokens[i + 4]), float(tokens[i + 5]))
            i += 6
            for k in range(1, 9):
                s = k / 8
                u = 1 - s
                current.append(
                    tuple(
                        u**3 * p0 + 3 * u * u * s * p1 + 3 * u * s * s * p2 + s**3 * p3
                        for p0, p1, p2, p3 in zip(point, c1, c2, end)
                    )
                )
            point = end
    if current:
        lines.append(current)
    return lines


def arc(center, radius, start, end, step=pi / 6):
    """Points on a circle from angle `start` to `end`, counter-clockwise in
    the y-down frame turning by `end - start`."""
    n = max(1, int(abs(end - start) / step))
    return [
        (center[0] + radius * cos(start + (end - start) * k / n),
         center[1] + radius * sin(start + (end - start) * k / n))
        for k in range(n + 1)
    ]


def outline(points, width: float) -> str:
    """A polyline stroked with round caps and joins, as one closed shape."""
    h = width / 2
    pts = [p for k, p in enumerate(points) if k == 0 or hypot(p[0] - points[k - 1][0], p[1] - points[k - 1][1]) > 1e-6]

    def side(sign):
        out = []
        for k, p in enumerate(pts):
            angles = []
            if k > 0:
                angles.append(atan2(p[1] - pts[k - 1][1], p[0] - pts[k - 1][0]))
            if k < len(pts) - 1:
                angles.append(atan2(pts[k + 1][1] - p[1], pts[k + 1][0] - p[0]))
            normals = [a + sign * pi / 2 for a in angles]
            if len(normals) == 2:
                turn = (angles[1] - angles[0] + pi) % (2 * pi) - pi
                if abs(turn) > pi / 9 and sign * turn < 0:
                    # The outer side of a sharp corner: round it.
                    out += arc(p, h, normals[0], normals[0] + turn)
                    continue
                if abs(turn) > pi / 9:
                    # The inner side: where the two offset edges meet.
                    mid = (normals[0] + normals[1]) / 2 if abs(normals[1] - normals[0]) < pi else (normals[0] + normals[1]) / 2 + pi
                    m = h / max(cos(turn / 2), 0.2)
                    out.append((p[0] + m * cos(mid), p[1] + m * sin(mid)))
                    continue
                mid = atan2(sin(normals[0]) + sin(normals[1]), cos(normals[0]) + cos(normals[1]))
                out.append((p[0] + h * cos(mid), p[1] + h * sin(mid)))
            else:
                out.append((p[0] + h * cos(normals[0]), p[1] + h * sin(normals[0])))
        return out

    left = side(-1)
    right = side(1)
    a_end = atan2(pts[-1][1] - pts[-2][1], pts[-1][0] - pts[-2][0])
    a_start = atan2(pts[1][1] - pts[0][1], pts[1][0] - pts[0][0])
    ring = (
        left
        + arc(pts[-1], h, a_end - pi / 2, a_end + pi / 2)[1:-1]
        + right[::-1]
        + arc(pts[0], h, a_start + pi / 2, a_start + 3 * pi / 2)[1:-1]
    )
    return "M" + "L".join(f"{x:.1f} {y:.1f}" for x, y in ring) + "Z"


def carved() -> str:
    """Every cream detail as closed shapes."""
    shapes = [outline(line, w) for d, w in LINES for line in parse(d)]
    shapes += [outline(line, EYE_WIDTH) for d in EYE for line in parse(d)]
    return "".join(shapes)


# One colour with the details cut through.
MONO = BODY + carved()


# --- SVG.

def svg_strokes() -> str:
    lines = "".join(
        f'\n    <path d="{d}" fill="none" stroke="{CREAM}" stroke-width="{w}" stroke-linecap="round"/>'
        for d, w in LINES
    )
    eye = "".join(
        f'\n    <path d="{d}" fill="none" stroke="{CREAM}" stroke-width="{EYE_WIDTH}"'
        ' stroke-linecap="round" stroke-linejoin="round"/>'
        for d in EYE
    )
    return f'<path d="{BODY}" fill="{INK}"/>{lines}{eye}'


def svg_mark() -> str:
    """The mark: the dog on herdr's cream tile, cropped by it."""
    return f"""<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 108 108">
  <clipPath id="tile"><rect width="108" height="108" rx="{TILE_RADIUS}"/></clipPath>
  <g clip-path="url(#tile)">
    <rect width="108" height="108" fill="{CREAM}"/>
    {svg_strokes()}
  </g>
</svg>
"""


def launcher_transform() -> str:
    return f"translate(54 54) scale({LAUNCHER_SCALE:.6f}) translate(-54 -54)"


def svg_foreground() -> str:
    return f"""<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 108 108">
  <g transform="{launcher_transform()}">
    {svg_strokes()}
  </g>
</svg>
"""


def svg_monochrome() -> str:
    return f"""<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 108 108">
  <g transform="{launcher_transform()}">
    <path fill="#000" fill-rule="evenodd" d="{MONO}"/>
  </g>
</svg>
"""


# --- Android vector drawables.

def argb(color: str) -> str:
    return "#FF" + color.removeprefix("#").upper()


HEADER = (
    '<?xml version="1.0" encoding="utf-8"?>\n'
    "<!-- Generated by branding/generate.py; edit that file instead. -->\n"
)


# A one-colour layer can only show a carved line as a hole, so every line's
# outline shares the body's even-odd path, well past lint's 800 characters
# (the body alone is ~640). VectorDrawable cannot erase, so the path cannot
# be split; these draw at icon sizes, where Android caches the bitmap.
LONG_PATH = (
    '    xmlns:tools="http://schemas.android.com/tools"\n'
    '    tools:ignore="VectorPath"\n'
)


def vector(body: str, size: int = 108, viewport: int = 108, long_path: bool = False) -> str:
    return (
        HEADER
        + '<vector xmlns:android="http://schemas.android.com/apk/res/android"\n'
        + (LONG_PATH if long_path else "")
        + f'    android:width="{size}dp" android:height="{size}dp"\n'
        f'    android:viewportWidth="{viewport}" android:viewportHeight="{viewport}">\n'
        f"{body}"
        "</vector>\n"
    )


def launcher_group(body: str) -> str:
    """The tile scaled onto the launcher's visible 72 units."""
    offset = 54 * (1 - LAUNCHER_SCALE)
    return (
        f'  <group android:translateX="{offset:.4f}" android:translateY="{offset:.4f}"'
        f' android:scaleX="{LAUNCHER_SCALE:.6f}" android:scaleY="{LAUNCHER_SCALE:.6f}">\n'
        f"{body}"
        "  </group>\n"
    )


def vector_foreground() -> str:
    lines = "".join(
        f'    <path android:pathData="{d}" android:strokeColor="{argb(CREAM)}"'
        f' android:strokeWidth="{w}" android:strokeLineCap="round"/>\n'
        for d, w in LINES
    )
    eye = "".join(
        f'    <path android:pathData="{d}" android:strokeColor="{argb(CREAM)}"'
        f' android:strokeWidth="{EYE_WIDTH}" android:strokeLineCap="round"'
        ' android:strokeLineJoin="round"/>\n'
        for d in EYE
    )
    return vector(
        launcher_group(
            f'    <path android:pathData="{BODY}" android:fillColor="{argb(INK)}"/>\n'
            + lines
            + eye
        )
    )


def vector_monochrome() -> str:
    return vector(
        launcher_group(
            f'    <path android:pathData="{MONO}" android:fillColor="#FF000000"'
            ' android:fillType="evenOdd"/>\n'
        ),
        long_path=True,
    )


def vector_background() -> str:
    return vector(f'  <path android:pathData="M0 0H108V108H0Z" android:fillColor="{argb(CREAM)}"/>\n')


def vector_status() -> str:
    """The notification icon: the launcher's circle, the one-colour dog in
    white, filling a 24dp square."""
    return vector(
        '  <group android:translateX="-18" android:translateY="-18">\n'
        '    <clip-path android:pathData="M18 54A36 36 0 1 1 90 54A36 36 0 1 1 18 54Z"/>\n'
        + launcher_group(
            f'    <path android:pathData="{MONO}" android:fillColor="#FFFFFFFF"'
            ' android:fillType="evenOdd"/>\n'
        )
        + "  </group>\n",
        size=24,
        viewport=72,
        long_path=True,
    )


def adaptive_icon() -> str:
    return (
        HEADER
        + '<adaptive-icon xmlns:android="http://schemas.android.com/apk/res/android">\n'
        '    <background android:drawable="@drawable/ic_launcher_background" />\n'
        '    <foreground android:drawable="@drawable/ic_launcher_foreground" />\n'
        '    <monochrome android:drawable="@drawable/ic_launcher_monochrome" />\n'
        "</adaptive-icon>\n"
    )


def write(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, newline="\n")


def main() -> None:
    write(ROOT / "mark.svg", svg_mark())
    write(ROOT / "foreground.svg", svg_foreground())
    write(ROOT / "monochrome.svg", svg_monochrome())
    drawable = APP_RES / "drawable"
    write(drawable / "ic_launcher_foreground.xml", vector_foreground())
    write(drawable / "ic_launcher_monochrome.xml", vector_monochrome())
    write(drawable / "ic_launcher_background.xml", vector_background())
    write(APP_RES / "mipmap-anydpi" / "ic_launcher.xml", adaptive_icon())
    write(CORE_RES / "drawable" / "ic_collie.xml", vector_status())


if __name__ == "__main__":
    main()
