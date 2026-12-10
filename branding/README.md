# Collie artwork

Collie works beside [herdr](https://herdr.dev), and its mark keeps herdr's
side view, facing left, and its two colours: charcoal `#303438` on cream
`#F4F1E9`, on a rounded tile. It shows a border collie, head and shoulders:
- one ear pricked and one folded;
- a long, sculpted muzzle;
- a feathered ruff with a white collar sweeping down it;
- an eye that is a terminal prompt, `>_`.

Collie is not made by or affiliated with herdr; the colours and view are
borrowed, the drawing is Collie's own.

## Where it comes from

- **`concept.png`**: Gemini drew it with its image tool. The user chose it
  from four concepts, after rejecting several rounds of geometric
  constructions as too cute and blobby.
- **`collie.svg`**: the concept traced (vtracer, black-and-white spline
  mode) and baked onto the 108-unit tile. The body runs past the right and
  bottom edges, and every cream detail is a hole in its shape (even-odd
  fill). This is the geometry everything else is made from.

## Generating

Run this from the repository root after any change to `collie.svg`
(standard library only):

```sh
python branding/generate.py
```

It writes:

- `mark.svg`, the mark on its tile;
- `foreground.svg` and `monochrome.svg`, the launcher icon's layers as SVG,
  for review;
- the Android app's adaptive launcher icon,
  `apps/android/app/src/main/res/mipmap-anydpi/ic_launcher.xml`. Its layers
  are in `drawable/`:
  - `ic_launcher_foreground`: the whole tile scaled onto the 72 units a
    launcher shows, so its mask crops the dog as the tile does;
  - `ic_launcher_monochrome`: the same shapes in one colour, for themed
    icons;
  - `ic_launcher_background`: plain cream;
- `ic_collie` in `apps/android/core/src/main/res/drawable/`: the
  notification icon, which is the launcher's circle in white.

A traced shape is one long path, longer than lint's 800 characters. Each
generated drawable therefore says `tools:ignore="VectorPath"`: these icons
draw at icon sizes, where Android caches the bitmap.
