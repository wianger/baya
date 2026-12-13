libghostty-vt-sys from libghostty-rs (uzaaft/libghostty-rs at 0d92d01e),
changed for Collie:

- It builds libghostty-vt 1.1.0 (tag `vt-1.1.0`) from the release's source
  tarball and the release's Zig package archive, both pinned by the SHA-256
  in the release's `SHA256SUMS`, so Zig's own fetcher is never used.
- Before building it applies `patches/*.patch` in name order:
  - `0001-primary-history-accounting.patch`: `ghostty_terminal_primary_history`,
    exact row numbers for the primary screen's history (pruned rows and a
    revision that advances on reset, erasing history and resize).
  - `0002-direct-placement-keeps-its-aspect.patch`: a Kitty placement given
    both columns and rows is letterboxed or pillarboxed and centred, as the
    Kitty spec says, instead of stretched (Ghostty's own tests follow).
  - `0003-virtual-runs-know-their-place.patch`: the render state's image
    list says where a run of placeholder cells sits in its virtual
    placement (`GHOSTTY_RENDER_STATE_IMAGE_DATA_KITTY_VIRTUAL_*`), so a
    renderer places the whole placement once and clips each run from it,
    without seams.
  Each patch records its ABI additions in `src/terminal/c/abi`
  (`symbols.txt` and the x86_64 Linux golden), so `zig build
  test-lib-vt-abi` passes on the patched tree.
- Windows also links `kernel32`, as Ghostty's own CMake build does.
- The bindings generator is left out. To regenerate `src/bindings.rs` and
  `src/layouts.rs` after changing the pin or a header patch: build the
  patched source with `zig build -Demit-lib-vt=true --prefix <install>`, then
  in a libghostty-rs checkout at the same commit run
  `GHOSTTY_DIR=<install> cargo run -p libghostty-vt-sys --features bindgen-tool --bin gen-bindings`
  (with `BINDGEN_EXTRA_CLANG_ARGS="-resource-dir=<clang resource dir> -nostdlibinc"`
  where the host's libc headers get in the way), and copy both files here.
