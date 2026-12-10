# Cockpit artwork

The mark is a perched baya weaver, drawn the way magpie draws its icon: one
ink silhouette with white cut in for the pale breast, the wing and tail
feathers and the crown of a breeding male. It is black and white only.

Everything comes from one geometry in `generate.py`. Run it from the
repository root after any change (standard library only):

```sh
python branding/generate.py
```

It writes:

- `mark.svg`, the mark; it is never drawn on a tile;
- `foreground.svg` and `monochrome.svg`, the launcher icon's layers as
  SVG, for review;
- the Android app's adaptive launcher icon:
  - `apps/android/app/src/main/res/mipmap-anydpi/ic_launcher.xml`;
  - its layers in `drawable/`: `ic_launcher_foreground`,
    `ic_launcher_monochrome` (themed icons) and `ic_launcher_background`,
    which is plain white;
- `ic_cockpit` in `apps/android/core/src/main/res/drawable/`, the
  notification icon: the monochrome bird, white on transparent.

The launcher masks the icon to its central 72 of 108 units, so the bird is
scaled into that circle. At 48 px, the wing edge and the feather lines are
just thick enough to stay apart.
