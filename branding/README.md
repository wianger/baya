# Collie artwork

Collie works beside [herdr](https://herdr.dev), so its mark is drawn in
herdr's manner: herdr's mark is a charcoal ram on a cream tile, with a
terminal prompt for an eye; Collie's is the dog that herds them. A border
collie, face on: one charcoal silhouette (`#303438`) on the same cream
(`#F4F1E9`), with cream cut in for the white blaze, muzzle and bib, one ear
standing and one tipped over. Its eyes are a prompt: `>`, and the cursor
`_` in herdr's orange (`#E8912A`), waiting for you.

Collie is not made by or affiliated with herdr; the colours are borrowed,
the drawing is Collie's own.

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
  - `ic_launcher_foreground`;
  - `ic_launcher_monochrome`, for themed icons, where every cream detail is a
    hole (even-odd fill; the prompt and cursor as outlines);
  - `ic_launcher_background`, plain cream;
- `ic_collie` in `apps/android/core/src/main/res/drawable/`, the
  notification icon: the monochrome dog, white, its head filling the square.

The launcher shows only the central 72 of 108 units, in a circle, and
guarantees 66: the dog is scaled (0.74) and lowered (4 units) until the
tips of its ears are inside that circle. The shoulders run off the bottom,
as a portrait's do.
