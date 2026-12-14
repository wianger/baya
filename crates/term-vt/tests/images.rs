//! The engine's images (design §5): one draw list per window, in host
//! pixels and painter's order, keyed by content; placeholder cells blank;
//! frames carrying the list only when it changed; history pages with
//! their own, and `image_rev` moving when history's change.

use core_ports::VtEngine as _;
use core_schema::ids::{ImageKey, TermId};
use core_schema::term::{
    CellRect, CellWidth, ImageDraw, ImageLayer, ImageRect, MAX_IMAGE_PLACEMENTS, TermFrame,
};
use term_vt::{Config, GhosttyEngine};

fn engine(cols: u16, rows: u16) -> GhosttyEngine {
    GhosttyEngine::new(TermId(1), cols, rows, Config::new(testkit::TERM_PROFILE))
}

/// A `w`×`h` RGB image all of `grey`, base64, and its key.
fn rgb(w: u32, h: u32, grey: u8) -> (String, ImageKey) {
    const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let pixels = vec![grey; (w * h * 3) as usize];
    let mut text = String::new();
    for chunk in pixels.chunks(3) {
        let n = (u32::from(chunk[0]) << 16) | (u32::from(chunk[1]) << 8) | u32::from(chunk[2]);
        for i in 0..4 {
            text.push(B64[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    let mut hash = blake3::Hasher::new();
    hash.update(&w.to_le_bytes());
    hash.update(&h.to_le_bytes());
    hash.update(&[3]);
    hash.update(&pixels);
    (text, ImageKey(*hash.finalize().as_bytes()))
}

fn put(vt: &mut GhosttyEngine, id: u32, (w, h): (u32, u32), keys: &str) -> ImageKey {
    let (data, key) = rgb(w, h, 0x80);
    vt.feed(format!("\x1b_Ga=T,i={id},f=24,s={w},v={h},q=2{keys};{data}\x1b\\").as_bytes());
    key
}

fn whole(w: u32, h: u32) -> ImageRect {
    ImageRect {
        x: 0,
        y: 0,
        width: w,
        height: h,
    }
}

#[test]
fn a_placement_is_drawn_in_host_pixels_keyed_by_its_content() {
    let mut vt = engine(40, 10);
    vt.feed(b"\x1b[3;5H");
    let key = put(&mut vt, 9, (15, 30), ",X=3,Y=4");
    let snapshot = vt.snapshot();
    assert_eq!((snapshot.cell_px.width, snapshot.cell_px.height), (10, 20));
    assert_eq!(
        snapshot.images,
        [ImageDraw {
            key,
            image_width: 15,
            image_height: 30,
            source: whole(15, 30),
            x: 4 * 10 + 3,
            y: 2 * 20 + 4,
            width: 15,
            height: 30,
            clip: CellRect {
                col: 4,
                row: 2,
                cols: 2,
                rows: 2,
            },
            // z = 0: over the text, as Kitty draws it.
            layer: ImageLayer::AboveText,
        }]
    );
    // The same picture under another ID, in another terminal, is the same key.
    let mut other = engine(20, 5);
    assert_eq!(put(&mut other, 70, (15, 30), ""), key);
    assert_eq!(other.snapshot().images[0].key, key);
}

#[test]
fn frames_carry_the_list_only_when_it_changes() {
    let mut vt = engine(40, 10);
    let start = vt.frame_no();
    put(&mut vt, 1, (10, 20), "");
    let Some(TermFrame::Diff(placed)) = vt.frame_since(start) else {
        panic!("a diff");
    };
    assert_eq!(placed.images.as_ref().map(Vec::len), Some(1));

    let at = vt.frame_no();
    vt.feed(b"text");
    let Some(TermFrame::Diff(text)) = vt.frame_since(at) else {
        panic!("a diff");
    };
    assert_eq!(text.images, None, "text alone carried the images");
    // A receiver from before both gets them.
    let Some(TermFrame::Diff(both)) = vt.frame_since(start) else {
        panic!("a diff");
    };
    assert_eq!(both.images, placed.images);

    let at = vt.frame_no();
    vt.feed(b"\x1b_Ga=d,d=I,i=1,q=2\x1b\\");
    let Some(TermFrame::Diff(gone)) = vt.frame_since(at) else {
        panic!("the last image going is a change");
    };
    assert_eq!(gone.images, Some(Vec::new()));
}

#[test]
fn the_list_is_in_painters_order_topmost_kept() {
    let mut vt = engine(80, 24);
    put(&mut vt, 2, (10, 20), ",z=5");
    put(&mut vt, 1, (10, 20), ",z=5");
    put(&mut vt, 3, (10, 20), ",z=-1073741825");
    put(&mut vt, 4, (10, 20), ",z=-3");
    put(&mut vt, 5, (10, 20), ",z=9");
    let layers: Vec<(ImageLayer, u32)> = vt
        .snapshot()
        .images
        .iter()
        .map(|d| (d.layer, d.image_width))
        .collect();
    assert_eq!(layers.len(), 5);
    assert_eq!(layers[0].0, ImageLayer::BelowBackground);
    assert_eq!(layers[1].0, ImageLayer::BelowText);
    assert!(layers[2..].iter().all(|(l, _)| *l == ImageLayer::AboveText));

    // Over the bound, the bottom ones go.
    let mut many = engine(80, 24);
    for id in 1..=300 {
        put(&mut many, id, (1, 1), &format!(",z={id}"));
    }
    let images = many.snapshot().images;
    assert_eq!(images.len(), MAX_IMAGE_PLACEMENTS);
}

#[test]
fn placeholder_runs_share_one_placement_and_their_cells_are_blank() {
    let mut vt = engine(40, 10);
    // A 2:1 image in a virtual grid of 3×2 cells (30×40 px): 30×15,
    // centred 12 px down.
    let (data, key) = rgb(2, 1, 0x80);
    vt.feed(format!("\x1b_Ga=T,U=1,i=7,f=24,s=2,v=1,c=3,r=2,q=2;{data}\x1b\\").as_bytes());
    // Its cells at column 5, rows 1 and 2, on a blue background.
    let row = |r: char| -> String {
        format!(
            "\x1b[44;38;5;7m\u{10EEEE}{r}\u{305}\u{10EEEE}{r}\u{30D}\u{10EEEE}{r}\u{30E}\x1b[0m"
        )
    };
    vt.feed(format!("\x1b[2;6H{}\x1b[3;6H{}", row('\u{305}'), row('\u{30D}')).as_bytes());
    let snapshot = vt.snapshot();
    let whole_placement = |r: i32| ImageDraw {
        key,
        image_width: 2,
        image_height: 1,
        source: whole(2, 1),
        x: 50,
        y: 20 + 12,
        width: 30,
        height: 15,
        clip: CellRect {
            col: 5,
            row: r,
            cols: 3,
            rows: 1,
        },
        layer: ImageLayer::BelowText,
    };
    assert_eq!(snapshot.images, [whole_placement(1), whole_placement(2)]);

    let styles: std::collections::BTreeMap<_, _> =
        snapshot.styles.iter().map(|e| (e.id, e.style)).collect();
    for line in &snapshot.lines[1..3] {
        let run = &line.runs[1];
        assert_eq!((run.cell.grapheme.as_str(), run.count), ("", 3));
        assert_eq!(run.cell.width, CellWidth::Narrow);
        let style = styles[&run.cell.style];
        assert_eq!(style.bg, core_schema::term::Color::Indexed(4));
        assert_eq!(style.fg, core_schema::term::Color::Default);
    }
}

#[test]
fn a_png_is_decoded() {
    // A 2×1 RGBA PNG: opaque red, half-transparent blue.
    const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAABCAYAAAD0In+KAAAADklEQVR4nGP4z8AAQg0AD3oDfnfpf5cAAAAASUVORK5CYII=";
    let mut vt = engine(20, 5);
    vt.feed(format!("\x1b_Ga=T,i=1,f=100,q=2;{PNG}\x1b\\").as_bytes());
    let images = vt.snapshot().images;
    assert_eq!(images.len(), 1, "the PNG was not drawn");
    assert_eq!((images[0].image_width, images[0].image_height), (2, 1));
}

#[test]
fn other_media_are_refused() {
    let mut vt = engine(20, 5);
    // t=f: a file named in base64 ("/etc/hostname").
    vt.feed(b"\x1b_Ga=T,i=1,t=f,f=24,s=1,v=1,q=2;L2V0Yy9ob3N0bmFtZQ==\x1b\\");
    vt.feed(b"\x1b_Ga=T,i=2,t=s,f=24,s=1,v=1,q=2;L2NvbGxpZQ==\x1b\\");
    assert_eq!(vt.snapshot().images, []);
}

#[test]
fn history_pages_carry_their_images_and_image_rev_moves() {
    let mut vt = engine(20, 5);
    let key = put(&mut vt, 3, (10, 20), "");
    let rev = vt.snapshot().history.image_rev;
    for i in 0..12 {
        vt.feed(format!("\r\nline {i}").as_bytes());
    }
    let history = vt.snapshot().history;
    assert_eq!(vt.snapshot().images, [], "scrolled off the screen");
    // The image's row is history's first, rows 0..=11 having scrolled.
    let page = vt.rows(history.generation, history.first, 6).unwrap();
    assert_eq!(page.image_rev, history.image_rev);
    assert_eq!(page.images.len(), 1);
    assert_eq!(page.images[0].key, key);
    assert_eq!((page.images[0].x, page.images[0].y), (0, 0));
    // A page starting below it still draws the part reaching into it: none
    // here, the image being one row.
    let later = vt
        .rows(
            history.generation,
            core_schema::term::RowId(history.first.0 + 1),
            4,
        )
        .unwrap();
    assert_eq!(later.images, []);

    // hc's repaint erases the screen: the image in history stays.
    vt.repaint(b"\x1b[H\x1b[2Jrepainted");
    let after = vt.snapshot().history;
    assert_eq!(
        vt.rows(after.generation, after.first, 6)
            .unwrap()
            .images
            .len(),
        1
    );

    // Deleting it moves image_rev, and pages no longer draw it.
    vt.feed(b"\x1b_Ga=d,d=I,i=3,q=2\x1b\\");
    let now = vt.snapshot().history;
    assert_ne!(now.image_rev, after.image_rev);
    assert_ne!(now.image_rev, rev);
    let page = vt.rows(now.generation, now.first, 6).unwrap();
    assert_eq!(page.images, []);
    assert_eq!(page.image_rev, now.image_rev);

    // Output alone never moves it.
    vt.feed(b"\r\nmore\r\nand more");
    assert_eq!(vt.snapshot().history.image_rev, now.image_rev);
}

#[test]
fn the_alternate_screen_has_its_own_images() {
    let mut vt = engine(20, 5);
    put(&mut vt, 1, (10, 20), "");
    vt.feed(b"\x1b[?1049h");
    assert_eq!(vt.snapshot().images, []);
    put(&mut vt, 2, (20, 20), "");
    assert_eq!(vt.snapshot().images[0].image_width, 20);
    vt.feed(b"\x1b[?1049l");
    let images = vt.snapshot().images;
    assert_eq!(images.len(), 1);
    assert_eq!(images[0].image_width, 10);
}

/// Pixels are kept for a host only: an engine that draws its own images
/// keeps none, and a host keeps a bounded number however small they are.
#[test]
fn captures_are_a_hosts_and_bounded_by_count() {
    let mut drawing = engine(20, 5);
    put(&mut drawing, 1, (1, 1), "");
    drawing.snapshot();
    assert_eq!(drawing.captured().len(), 0);

    let mut host = GhosttyEngine::new(
        TermId(2),
        20,
        5,
        Config::new(testkit::TERM_PROFILE).capturing(),
    );
    for n in 0..400u32 {
        // One image replaced over and over, each a different grey.
        let (data, _) = rgb(1, 1, (n % 251) as u8);
        host.feed(format!("\x1b_Ga=T,i=1,f=24,s=1,v=1,q=2;{data}\x1b\\").as_bytes());
        host.snapshot();
    }
    let captured = host.captured();
    assert_ne!(captured.len(), 0);
    assert!(captured.len() <= 256, "{} kept", captured.len());
    assert_eq!(host.captured().len(), 0, "taken once");
}

/// An image the terminal still has, scrolled into history, stays readable
/// however many others come and go.
#[test]
fn a_kept_image_stays_readable_past_many_others() {
    let mut vt = engine(20, 5);
    let kept = put(&mut vt, 1, (2, 2), "");
    vt.snapshot();
    vt.feed(&b"\r\n".repeat(10));
    vt.snapshot();
    for n in 0..4200u32 {
        let (data, _) = rgb(1, 1, u8::try_from(n % 251).unwrap());
        vt.feed(format!("\x1b_Ga=T,i=2,f=24,s=1,v=1,q=2,C=1;{data}\x1b\\").as_bytes());
        vt.snapshot();
    }
    assert!(vt.image(kept).is_some(), "the kept image was forgotten");
}
#[test]
fn moving_a_relative_placement_in_history_changes_image_rev() {
    let mut vt = engine(20, 5);
    put(&mut vt, 1, (1, 1), ",p=1,C=1");
    let child = put(&mut vt, 2, (1, 2), ",p=2,P=1,Q=1,H=2,V=0");
    for _ in 0..9 {
        vt.feed(b"\r\nline");
    }

    let child_positions = |images: &[ImageDraw]| {
        images
            .iter()
            .filter(|draw| draw.key == child)
            .map(|draw| (draw.x, draw.y))
            .collect::<Vec<_>>()
    };
    let before = vt.snapshot().history;
    let old = vt.rows(before.generation, before.first, 5).unwrap();
    assert_eq!(old.image_rev, before.image_rev);
    assert_eq!(child_positions(&old.images), [(20, 0)]);

    // libghostty-vt 1.1.0 returns None from rect() for relative placements
    // even with a pinned parent. Storage exposes pixel offsets X/Y, but
    // neither the parent IDs P/Q nor the relative cell offsets H/V.
    vt.feed(b"\x1b_Ga=p,i=2,p=2,P=1,Q=1,H=5,V=0,q=2\x1b\\");
    let after = vt.snapshot().history;
    let new = vt.rows(after.generation, after.first, 5).unwrap();
    assert_eq!(child_positions(&new.images), [(50, 0)]);
    assert_eq!(new.image_rev, after.image_rev);
    assert_ne!(
        after.image_rev, before.image_rev,
        "the child moved from x=20 to x=50, so the cached page is stale"
    );
}

#[test]
fn a_virtual_parents_relative_child_is_drawn_once_across_history_viewports() {
    let mut vt = engine(20, 3);
    put(&mut vt, 1, (1, 6), ",p=1,U=1,c=1,r=6");
    let child = put(&mut vt, 2, (1, 1), ",p=2,P=1,Q=1,H=2,V=0");

    // Six placeholder rows in column zero span two three-row viewports.
    for row in [
        '\u{305}', '\u{30d}', '\u{30e}', '\u{310}', '\u{312}', '\u{33d}',
    ] {
        vt.feed(format!("\x1b[38;5;1m\u{10EEEE}{row}\u{305}\x1b[0m\r\n").as_bytes());
    }
    vt.feed(b"\r\n\r\n\r\n");

    // libghostty-vt 1.1.0 returns None from rect() for both parent and
    // child. The render iterator resolves the child from captured rows
    // alone. kitty_virtual() gives grid coordinates only for parent runs.
    let history = vt.snapshot().history;
    let page = vt.rows(history.generation, history.first, 6).unwrap();
    assert_eq!(page.rows.len(), 6);
    let children: Vec<_> = page
        .images
        .iter()
        .filter(|draw| draw.key == child)
        .map(|draw| (draw.x, draw.y))
        .collect();
    assert_eq!(
        children,
        [(20, 0)],
        "the second viewport continues the same parent at row 3"
    );
}
