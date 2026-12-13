//! Kitty graphics as Collie relies on them, against the vendored Ghostty:
//! each defect found in the Ghostty Collie used to pin, the aspect patch,
//! hc's repaint, placeholders, and animation left unplayed.

use libghostty_vt::RenderState;
use libghostty_vt::Terminal;
use libghostty_vt::render::{ImageIterator, KittyPlacementKind};

const CELL: (u32, u32) = (10, 20);

/// A terminal like the host's: 10×20 px cells, images on.
fn terminal(cols: u16, rows: u16) -> Terminal<'static> {
    let mut t = Terminal::new(cols, rows).unwrap();
    t.resize(cols, rows, CELL.0, CELL.1).unwrap();
    t.set_kitty_image_storage_limit(Some(64 << 20)).unwrap();
    t
}

/// One drawn placement, as the render state resolves it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Drawn {
    image: u32,
    kind: Option<KittyPlacementKind>,
    col: i32,
    row: i32,
    cols: u32,
    rows: u32,
    offset: (u32, u32),
    size: (u32, u32),
    source: (u32, u32, u32, u32),
}

fn drawn(t: &Terminal<'_>) -> Vec<Drawn> {
    let mut state = RenderState::new().unwrap();
    let snapshot = state.update(t).unwrap();
    let mut images = ImageIterator::new().unwrap();
    let mut iteration = images.update(&snapshot).unwrap();
    let mut out = Vec::new();
    while let Some(p) = iteration.next() {
        out.push(Drawn {
            image: p.image_id().unwrap(),
            kind: p.kitty_kind().unwrap(),
            col: p.viewport_col().unwrap(),
            row: p.viewport_row().unwrap(),
            cols: p.grid_cols().unwrap(),
            rows: p.grid_rows().unwrap(),
            offset: (p.cell_offset_x().unwrap(), p.cell_offset_y().unwrap()),
            size: (p.pixel_width().unwrap(), p.pixel_height().unwrap()),
            source: (
                p.source_x().unwrap(),
                p.source_y().unwrap(),
                p.source_width().unwrap(),
                p.source_height().unwrap(),
            ),
        });
    }
    out.sort_by_key(|d| (d.image, d.row, d.col));
    out
}

fn kept(t: &Terminal<'_>, id: u32) -> bool {
    t.kitty_graphics().unwrap().image(id).is_some()
}

/// `w`×`h` opaque grey RGB pixels, base64.
fn rgb(w: usize, h: usize) -> String {
    rgb_of(w, h, 0x80)
}

/// `w`×`h` RGB pixels of one `value`, base64.
fn rgb_of(w: usize, h: usize, value: u8) -> String {
    const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes = vec![value; w * h * 3];
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0_u32, |n, (i, &b)| n | (u32::from(b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(B64[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Transmits image `id` of `w`×`h` and places it with `keys`.
fn put(t: &mut Terminal<'_>, id: u32, (w, h): (usize, usize), keys: &str) {
    let data = rgb(w, h);
    t.vt_write(format!("\x1b_Ga=T,i={id},f=24,s={w},v={h},q=2{keys};{data}\x1b\\").as_bytes());
}

#[test]
fn a_direct_placement_is_drawn_at_the_cursor() {
    let mut t = terminal(80, 24);
    t.vt_write(b"\x1b[3;5H");
    put(&mut t, 1, (20, 40), "");
    let d = drawn(&t);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!((d[0].col, d[0].row), (4, 2));
    assert_eq!((d[0].cols, d[0].rows), (2, 2));
    assert_eq!(d[0].size, (20, 40));
    assert_eq!(d[0].kind, Some(KittyPlacementKind::Fixed));
}

#[test]
fn both_columns_and_rows_keep_the_aspect_centred() {
    // A 2:1 image in a 4×4 box of 10×20 cells (40×80 px): full width,
    // 20 px tall, 30 px down. Kitty's spec letterboxes; Collie patches
    // Ghostty, which stretched.
    let mut t = terminal(80, 24);
    put(&mut t, 1, (2, 1), ",c=4,r=4");
    let d = drawn(&t);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!((d[0].cols, d[0].rows), (4, 4));
    assert_eq!(d[0].size, (40, 20));
    assert_eq!(d[0].offset, (0, 30));

    // A tall one pillarboxes: 1:4 in 40×80 → 20×80, 10 px in.
    put(&mut t, 2, (1, 4), ",c=4,r=4");
    let tall = drawn(&t).into_iter().find(|d| d.image == 2).unwrap();
    assert_eq!(tall.size, (20, 80));
    assert_eq!(tall.offset, (10, 0));
}

#[test]
fn a_relative_placement_follows_its_parent() {
    let mut t = terminal(80, 24);
    t.vt_write(b"\x1b[5;10H");
    put(&mut t, 1, (20, 20), ",p=1");
    // Child: two cells right, one down of its parent, wherever the cursor is.
    t.vt_write(b"\x1b[1;1H");
    put(&mut t, 2, (10, 10), ",p=2,P=1,Q=1,H=2,V=1");
    let d = drawn(&t);
    let parent = d.iter().find(|d| d.image == 1).unwrap();
    let child = d.iter().find(|d| d.image == 2).unwrap();
    assert_eq!((parent.col, parent.row), (9, 4));
    assert_eq!((child.col, child.row), (11, 5), "{d:?}");
    assert_eq!(child.kind, Some(KittyPlacementKind::Relative));

    // Deleting the parent takes the child too.
    t.vt_write(b"\x1b_Ga=d,d=i,i=1,p=1,q=2\x1b\\");
    assert_eq!(drawn(&t), []);
}

#[test]
fn retransmitting_an_image_drops_its_placements() {
    let mut t = terminal(80, 24);
    put(&mut t, 1, (10, 10), "");
    assert_eq!(drawn(&t).len(), 1);
    let data = rgb(10, 10);
    t.vt_write(format!("\x1b_Ga=t,i=1,f=24,s=10,v=10,q=2;{data}\x1b\\").as_bytes());
    assert!(drawn(&t).is_empty(), "the old placement stayed");
    assert!(kept(&t, 1));
}

#[test]
fn a_range_delete_takes_only_its_range() {
    let mut t = terminal(80, 24);
    for id in [41, 42, 43] {
        put(&mut t, id, (10, 10), "");
    }
    t.vt_write(b"\x1b_Ga=d,d=r,x=42,y=42,q=2\x1b\\");
    let left: Vec<u32> = drawn(&t).iter().map(|d| d.image).collect();
    assert_eq!(left, [41, 43]);
}

#[test]
fn a_delete_between_chunks_abandons_the_upload() {
    let mut t = terminal(80, 24);
    let data = rgb(4, 4);
    let (first, rest) = data.split_at(16);
    t.vt_write(format!("\x1b_Ga=T,i=7,f=24,s=4,v=4,q=2,m=1;{first}\x1b\\").as_bytes());
    t.vt_write(b"\x1b_Ga=d,d=I,i=7,q=2\x1b\\");
    t.vt_write(format!("\x1b_Gm=0;{rest}\x1b\\").as_bytes());
    assert!(!kept(&t, 7));
    assert_eq!(drawn(&t), []);
}

#[test]
fn a_reset_keeps_the_storage_limit() {
    let mut t = terminal(80, 24);
    t.set_kitty_image_storage_limit(Some(1 << 20)).unwrap();
    t.vt_write(b"\x1bc");
    assert_eq!(t.kitty_image_storage_limit().unwrap(), 1 << 20);
}

#[test]
fn an_image_exactly_at_the_limit_is_kept() {
    let mut t = terminal(80, 24);
    // 32×32 RGB is 3,072 bytes.
    t.set_kitty_image_storage_limit(Some(3072)).unwrap();
    put(&mut t, 1, (32, 32), "");
    put(&mut t, 2, (32, 32), "");
    assert!(kept(&t, 2), "the newest image was lost");
    assert!(!kept(&t, 1), "the oldest should make room");
}

#[test]
fn a_placement_pruned_with_its_rows_is_not_drawn() {
    let mut t = terminal(40, 10);
    t.set_scrollback_max_bytes(Some(64 << 10)).unwrap();
    t.vt_write(b"\x1b[2;15H");
    put(&mut t, 1, (10, 20), "");
    for i in 0..20_000 {
        t.vt_write(format!("line {i}\r\n").as_bytes());
    }
    t.scroll_viewport(libghostty_vt::terminal::ScrollViewport::Top)
        .unwrap();
    assert!(
        drawn(&t).is_empty(),
        "drawn after its rows went: {:?}",
        drawn(&t)
    );
}

#[test]
fn hc_s_repaint_keeps_what_scrolled_into_history() {
    // hc starts every repaint with CAN, DECSTR, modes, CSI H, CSI 2J.
    const REPAINT: &[u8] = b"\x18\x1b[!p\x1b[?1049l\x1b[H\x1b[2J\x1b[3g\x1b[H\x1b[0m";
    let mut t = terminal(80, 24);
    put(&mut t, 1, (10, 20), "");
    for _ in 0..30 {
        t.vt_write(b"line\r\n");
    }
    put(&mut t, 2, (10, 20), "");
    t.vt_write(REPAINT);
    assert!(kept(&t, 1), "a placement in history went with the repaint");
    assert!(!kept(&t, 2), "a placement on the screen outlived the clear");
}

#[test]
fn placeholders_resolve_into_runs() {
    let mut t = terminal(80, 24);
    // Image 7, a virtual placement of 2×1 cells, then its placeholders:
    // fg colour 7 names the image, diacritics row 0 and columns 0, 1.
    let data = rgb(20, 20);
    t.vt_write(format!("\x1b_Ga=T,i=7,U=1,f=24,s=20,v=20,c=2,r=1,q=2;{data}\x1b\\").as_bytes());
    t.vt_write(
        "\x1b[38;5;7m\u{10EEEE}\u{305}\u{305}\u{10EEEE}\u{305}\u{30D}\x1b[0m\r\n".as_bytes(),
    );
    let d = drawn(&t);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].kind, Some(KittyPlacementKind::Virtual));
    assert_eq!((d[0].col, d[0].row, d[0].cols, d[0].rows), (0, 0, 2, 1));
    // A square image in a 20×20 px box: centred, whole.
    assert_eq!(d[0].size, (20, 20));
    assert_eq!(d[0].source, (0, 0, 20, 20));

    // hc's repaint keeps both the image and its placeholder cells.
    t.vt_write(b"\x18\x1b[!p\x1b[H\x1b[2J\x1b[H");
    t.vt_write("\x1b[38;5;7m\u{10EEEE}\u{305}\u{305}\u{10EEEE}\u{305}\u{30D}\x1b[0m".as_bytes());
    assert_eq!(drawn(&t).len(), 1);
}

#[test]
fn an_animation_shows_its_current_frame_until_ticked() {
    let mut t = terminal(80, 24);
    put(&mut t, 1, (2, 2), "");
    let pixels = |t: &Terminal<'_>| {
        let graphics = t.kitty_graphics().unwrap();
        let image = graphics.image(1).unwrap();
        image.data().unwrap().map(<[u8]>::to_vec)
    };
    let before = pixels(&t);
    // A second, white frame, then "play": nothing moves without a tick.
    let frame = rgb_of(2, 2, 0xff);
    t.vt_write(format!("\x1b_Ga=f,i=1,f=24,s=2,v=2,q=2;{frame}\x1b\\").as_bytes());
    t.vt_write(b"\x1b_Ga=a,i=1,s=3,q=2\x1b\\");
    assert!(before.is_some_and(|b| b.iter().all(|&v| v == 0x80)));
    // Adding a frame stores the image as RGBA; its colour is the first
    // frame's still.
    let after = pixels(&t).unwrap();
    assert!(
        after.chunks(4).all(|px| px[..3] == [0x80; 3]),
        "the displayed frame changed without a tick: {after:?}"
    );
}
