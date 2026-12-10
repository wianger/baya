# Collie artwork

Collie works beside [herdr](https://herdr.dev), and its mark is drawn as
herdr's own: the same side view facing left, herdr's two colours (charcoal
`#303438` on cream `#F4F1E9`), one heavy silhouette that the rounded tile
crops, details carved in as cream lines, and a terminal prompt for an eye.
Where herdr's ram has its horn curl and `>-`, Collie's border collie has a
pointed ear with its tip folded forward, the white blaze down its muzzle,
the edge of its ruff and white collar, and `>_`.

Collie is not made by or affiliated with herdr; the colours and manner are
borrowed, the drawing is Collie's own.

Everything comes from one geometry in `generate.py`. Run it from the
repository root after any change (standard library only):

```sh
python branding/generate.py
```

It writes:

- `mark.svg`, the mark on its tile;
- `foreground.svg` and `monochrome.svg`, the launcher icon's layers as
  SVG, for review;
- the Android app's adaptive launcher icon,
  `apps/android/app/src/main/res/mipmap-anydpi/ic_launcher.xml`, with its
  layers in `drawable/`:
  - `ic_launcher_foreground`: the whole tile scaled onto the 72 units a
    launcher shows, so its mask crops the dog as the tile does;
  - `ic_launcher_monochrome`, for themed icons: one colour, every carved
    line cut through;
  - `ic_launcher_background`, plain cream;
- `ic_collie` in `apps/android/core/src/main/res/drawable/`, the
  notification icon: the launcher's circle in white, the lines cut through.

One-colour layers can only show a line as a hole, so the generator turns
each carved line into its outline (curves flattened, round caps and joins)
and cuts them all with an even-odd fill. That is why no two lines touch: the
ruff's edge and the collar stop short of each other, as herdr's horn curl
leaves gaps.
