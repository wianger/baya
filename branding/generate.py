"""Generate Collie's artwork from one geometry: a border collie, face on.

Collie works beside herdr, so it is drawn in herdr's manner: one charcoal
silhouette on a cream tile, with cream cut in for the collie's white blaze,
muzzle and bib. Its eyes make a terminal prompt, `>` and an orange `_`: the
cursor waiting for you. Run from the repository root:

    python branding/generate.py

It writes the SVGs in branding/ (the mark, and the launcher icon's layers
for review), the Android app's adaptive launcher icon (foreground,
monochrome for themed icons, background) and the notification icon
`ic_collie` of `:core`, as vector drawables. Only the standard library is
needed.
"""
from math import hypot
from pathlib import Path

ROOT = Path(__file__).resolve().parent
ANDROID = ROOT.parent / "apps/android"
APP_RES = ANDROID / "app/src/main/res"
CORE_RES = ANDROID / "core/src/main/res"

# herdr's own colours: the ink and the tile of its mark, the accent of its site.
INK = "#303438"
CREAM = "#F4F1E9"
ORANGE = "#E8912A"

# 108-unit grid (the adaptive icon canvas), the dog drawn about x = 54.
FACE = (
    "M54 30C66 30 76 36 81 45C86 53 85 62 80 70C74 78 65 84 54 86"
    "C43 84 34 78 28 70C23 62 22 53 27 45C32 36 42 30 54 30Z"
)
# The left ear stands; the right one stands with its tip folded over.
EAR_LEFT = "M27 47C25 38 24 26 25 15C25.5 12.5 27.5 12 29.5 13.5C36 19 42 26 46 33Z"
EAR_RIGHT = (
    "M62 33C67 25 73 19.5 78.5 17C81.5 15.8 84.5 16.6 86.5 19C89 22 90.5 26 91 30.5"
    "C91.1 31.8 89.8 32.3 88.9 31.4C87.6 30 86.2 29 84.8 28.6C84.6 35 83.4 41.5 81 47Z"
)
FOLD = "M80.5 18.6C82.6 21.5 84 25 84.8 28.6"
SHOULDERS = "M8 108C10 95 19 84 32 79C38 84 46 87 54 88C62 87 70 84 76 79C89 84 98 95 100 108Z"
BLAZE = (
    "M52 31.5H56C56 41 57 50 59 57C63.5 61 66.5 67 65.5 73.5C64 80 59 84 54 84"
    "C49 84 44 80 42.5 73.5C41.5 67 44.5 61 49 57C51 50 52 41 52 31.5Z"
)
BIB = "M39 108L54 90L69 108Z"
NOSE = "M49.5 65.5C51 64 57 64 58.5 66C59 67.5 56.5 70.5 54 70.5C51.5 70.5 49 67.5 49.5 65.5Z"
# The eyes: a prompt and its cursor.
PROMPT = ((37, 48), (43, 52), (37, 56))
PROMPT_WIDTH = 2.6
CURSOR = ((64.5, 56), (72, 56))
CURSOR_WIDTH = 2.8
FOLD_WIDTH = 1.6

# The launcher shows a 72-unit circle of the canvas and keeps only 66 safe:
# the dog is scaled and lowered until its ears are inside that.
SAFE_SCALE = 0.74
SAFE_DROP = 4
ANCHOR = (54, 58)


def place(scale: float, drop: float = 0) -> str:
    cx, cy = ANCHOR
    return f"translate({cx} {cy + drop}) scale({scale}) translate({-cx} {-cy})"


def polyline(points) -> str:
    return "M" + "L".join(f"{x} {y}" for x, y in points)


def chevron_outline() -> str:
    """The prompt as a filled shape (mitred, square-ended), for layers that
    can only cut holes."""
    (ax, ay), (bx, by), (cx, cy) = PROMPT
    h = PROMPT_WIDTH / 2

    def unit(dx, dy):
        n = hypot(dx, dy)
        return dx / n, dy / n

    u1 = unit(bx - ax, by - ay)
    u2 = unit(cx - bx, cy - by)
    n1 = (u1[1] * h, -u1[0] * h)
    n2 = (u2[1] * h, -u2[0] * h)
    # Ends extended by half the width, as a square cap would.
    a = (ax - u1[0] * h, ay - u1[1] * h)
    c = (cx + u2[0] * h, cy + u2[1] * h)
    # The mitre at the point: where the offset edges meet.
    bis = unit(n1[0] + n2[0], n1[1] + n2[1])
    cos_half = (bis[0] * n1[0] + bis[1] * n1[1]) / h
    m = h / cos_half
    outer = (bx + bis[0] * m, by + bis[1] * m)
    inner = (bx - bis[0] * m, by - bis[1] * m)
    pts = [
        (a[0] + n1[0], a[1] + n1[1]),
        outer,
        (c[0] + n2[0], c[1] + n2[1]),
        (c[0] - n2[0], c[1] - n2[1]),
        inner,
        (a[0] - n1[0], a[1] - n1[1]),
    ]
    return "M" + "L".join(f"{x:.3f} {y:.3f}" for x, y in pts) + "Z"


def cursor_outline() -> str:
    (x0, y), (x1, _) = CURSOR
    r = CURSOR_WIDTH / 2
    return (
        f"M{x0} {y - r}H{x1}A{r} {r} 0 0 1 {x1} {y + r}"
        f"H{x0}A{r} {r} 0 0 1 {x0} {y - r}Z"
    )


# One colour, the cream cut out: the face with its blaze, eyes and nose
# (even-odd), the ears, and the shoulders with their bib.
MONO = (
    (EAR_LEFT, "nonZero"),
    (EAR_RIGHT, "nonZero"),
    (SHOULDERS + BIB, "evenOdd"),
    (FACE + BLAZE + NOSE + chevron_outline() + cursor_outline(), "evenOdd"),
)


def svg_dog() -> str:
    return f"""<path d="{SHOULDERS}" fill="{INK}"/>
    <path d="{BIB}" fill="{CREAM}"/>
    <path d="{EAR_LEFT}" fill="{INK}"/>
    <path d="{EAR_RIGHT}" fill="{INK}"/>
    <path d="{FOLD}" fill="none" stroke="{CREAM}" stroke-width="{FOLD_WIDTH}" stroke-linecap="round"/>
    <path d="{FACE}" fill="{INK}"/>
    <path d="{BLAZE}" fill="{CREAM}"/>
    <path d="{NOSE}" fill="{INK}"/>
    <path d="{polyline(PROMPT)}" fill="none" stroke="{CREAM}" stroke-width="{PROMPT_WIDTH}" stroke-linecap="round" stroke-linejoin="round"/>
    <path d="{polyline(CURSOR)}" stroke="{ORANGE}" stroke-width="{CURSOR_WIDTH}" stroke-linecap="round"/>"""


def svg_mark() -> str:
    """The mark: the dog on herdr's cream tile, cropped by it."""
    return f"""<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 108 108">
  <clipPath id="tile"><rect width="108" height="108" rx="24"/></clipPath>
  <g clip-path="url(#tile)">
    <rect width="108" height="108" fill="{CREAM}"/>
    {svg_dog()}
  </g>
</svg>
"""


def svg_foreground() -> str:
    return f"""<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 108 108">
  <g transform="{place(SAFE_SCALE, SAFE_DROP)}">
    {svg_dog()}
  </g>
</svg>
"""


def svg_monochrome() -> str:
    paths = "".join(
        f'\n    <path fill="#000" fill-rule="{"evenodd" if rule == "evenOdd" else "nonzero"}" d="{d}"/>'
        for d, rule in MONO
    )
    return f"""<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 108 108">
  <g transform="{place(SAFE_SCALE, SAFE_DROP)}">{paths}
  </g>
</svg>
"""


def argb(color: str) -> str:
    return "#FF" + color.removeprefix("#").upper()


HEADER = '<?xml version="1.0" encoding="utf-8"?>\n<!-- Generated by branding/generate.py; edit that file instead. -->\n'


def vector(body: str) -> str:
    return (
        HEADER
        + '<vector xmlns:android="http://schemas.android.com/apk/res/android"\n'
        '    android:width="108dp" android:height="108dp"\n'
        '    android:viewportWidth="108" android:viewportHeight="108">\n'
        f"{body}"
        "</vector>\n"
    )


def group(body: str) -> str:
    """The dog, scaled and lowered into the launcher's safe circle."""
    cx, cy = ANCHOR
    return (
        f'  <group android:translateX="{cx}" android:translateY="{cy + SAFE_DROP}">\n'
        f'    <group android:scaleX="{SAFE_SCALE}" android:scaleY="{SAFE_SCALE}">\n'
        f'      <group android:translateX="{-cx}" android:translateY="{-cy}">\n'
        f"{body}"
        "      </group>\n    </group>\n  </group>\n"
    )


def fill(d: str, color: str, rule: str = "nonZero") -> str:
    return f'        <path android:pathData="{d}" android:fillColor="{argb(color)}" android:fillType="{rule}"/>\n'


def stroke(d: str, color: str, width: float, join: bool = False) -> str:
    joint = ' android:strokeLineJoin="round"' if join else ""
    return (
        f'        <path android:pathData="{d}" android:strokeColor="{argb(color)}"'
        f' android:strokeWidth="{width}" android:strokeLineCap="round"{joint}/>\n'
    )


def vector_foreground() -> str:
    return vector(
        group(
            fill(SHOULDERS, INK)
            + fill(BIB, CREAM)
            + fill(EAR_LEFT, INK)
            + fill(EAR_RIGHT, INK)
            + stroke(FOLD, CREAM, FOLD_WIDTH)
            + fill(FACE, INK)
            + fill(BLAZE, CREAM)
            + fill(NOSE, INK)
            + stroke(polyline(PROMPT), CREAM, PROMPT_WIDTH, join=True)
            + stroke(polyline(CURSOR), ORANGE, CURSOR_WIDTH)
        )
    )


def vector_monochrome() -> str:
    return vector(group("".join(fill(d, "#000000", rule) for d, rule in MONO)))


def vector_background() -> str:
    return vector(f'  <path android:pathData="M0 0H108V108H0Z" android:fillColor="{argb(CREAM)}"/>\n')


def vector_status() -> str:
    """The notification icon: the one-colour dog, white, its head filling a
    24dp square (the shoulders run off its bottom edge)."""
    return (
        HEADER
        + '<vector xmlns:android="http://schemas.android.com/apk/res/android"\n'
        '    android:width="24dp" android:height="24dp"\n'
        '    android:viewportWidth="80" android:viewportHeight="80">\n'
        '  <group android:translateX="-18" android:translateY="-11">\n'
        + "".join(
            f'    <path android:pathData="{d}" android:fillColor="#FFFFFFFF" android:fillType="{rule}"/>\n'
            for d, rule in MONO
        )
        + "  </group>\n</vector>\n"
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
