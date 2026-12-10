# Collie artwork

Collie works beside [herdr](https://herdr.dev), and its mark is drawn as
herdr's own: the same side view facing left, herdr's two colours (charcoal
`#303438` on cream `#F4F1E9`), one heavy silhouette that the rounded tile
crops, and two bold carvings, nothing finer. Where herdr's ram has its horn
curl and a `>-` eye, Collie's border collie has the inside edge of its
pricked ear and a `>_` eye. Its breed is in the silhouette: a blunt, deep
muzzle and a shaggy chest in two tufts. The eye is sized after herdr's
(stroke 3.5, the `>` 9.6 tall on the 108-unit grid); the ear carving is
3.7 wide, as herdr's horn carving is.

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
  - `ic_launcher_monochrome`, for themed icons: one colour, the carvings
    cut through;
  - `ic_launcher_background`, plain cream;
- `ic_collie` in `apps/android/core/src/main/res/drawable/`, the
  notification icon: the launcher's circle in white, the lines cut through.

One-colour layers can only show a carving as a hole, so the generator turns
each into its outline (curves flattened, round caps and joins) and cuts it
with an even-odd fill; that is why no carving may touch the outline or
another carving.

The design was worked out with Gemini, round by round: finer lines for the
collie's white blaze, mouth, ruff and collar were dropped (they turned it
into line illustration, and vanish at 24 px), and a folded ear tip was
dropped for a pricked ear (a fold closes into a blob at launcher sizes).
