//! The whole picture, images in each layer included: the GPU draws what
//! the CPU draws, pixel for pixel within rounding. With `COLLIE_SNAPSHOT` set to a directory the picture
//! is also written there as PNG, drawn with the system fonts found in
//! `COLLIE_SYSTEM_FONTS` (a directory) when that is set too.

use std::sync::Arc;

use core_schema::ids::StyleId;
use core_schema::term::{CellWidth, Color, CursorShape, Row, Run, Style, Underline};
use read_fonts::{FileRef, TableProvider as _};

use crate::atlas::Atlas;
use crate::color::tests::theme;
use crate::cpu::{Canvas, Place};
use crate::font::tests::{Nothing, bundled};
use crate::font::{Fallback, FontData, Fonts, SystemFont};
use crate::gpu::{AtlasLimits, Gpu, Transform, read_back};
use crate::image::tests::{draw, png};
use crate::image::{Cells, Look, Shown, Window, decode, place};
use crate::layout::tests::{cell, line, screen};
use crate::layout::{Layout, Overlay, Tools};
use crate::raster::Raster;

/// Every font in a directory, tried in name order.
struct Dir(Vec<(String, u32)>);

impl Dir {
    fn read(dir: &str) -> Self {
        let mut files: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path().to_string_lossy().into_owned())
            .collect();
        files.sort();
        let mut fonts = Vec::new();
        for path in files {
            let bytes = std::fs::read(&path).unwrap();
            let count = match FileRef::new(&bytes) {
                Ok(FileRef::Collection(c)) => c.len(),
                _ => 1,
            };
            // A CJK collection's third font is Simplified Chinese.
            let preferred = if count > 2 { 2 } else { 0 };
            fonts.push((path.clone(), preferred));
            fonts.extend(
                (0..count)
                    .filter(|i| *i != preferred)
                    .map(|i| (path.clone(), i)),
            );
        }
        Self(fonts)
    }
}

impl Fallback for Dir {
    fn find(&mut self, text: &str, _: bool, _: bool) -> Option<SystemFont> {
        self.0.iter().find_map(|(path, index)| {
            let bytes = std::fs::read(path).ok()?;
            let font = read_fonts::FontRef::from_index(&bytes, *index).ok()?;
            let cmap = font.cmap().ok()?;
            text.chars()
                .filter(|c| !matches!(c, '\u{200D}' | '\u{FE0F}'))
                .all(|c| cmap.map_codepoint(c).is_some())
                .then(|| SystemFont {
                    path: path.clone(),
                    index: *index,
                })
        })
    }

    fn load(&mut self, font: &SystemFont) -> Option<FontData> {
        Some(Arc::new(std::fs::read(&font.path).ok()?))
    }
}

fn styled(text: &str, style: u16) -> Vec<Run> {
    text.chars()
        .map(|c| cell(&c.to_string(), CellWidth::Narrow, style))
        .collect()
}

fn row(mut runs: Vec<Run>, cols: u16) -> Row {
    let used: u16 = runs
        .iter()
        .map(|r| r.count * u16::try_from(r.cell.width.columns()).unwrap())
        .sum();
    if used < cols {
        runs.push(Run {
            count: cols - used,
            ..cell("", CellWidth::Narrow, 0)
        });
    }
    Row {
        runs,
        wrapped: false,
        links: Vec::new(),
    }
}

/// A screen that touches every path: styles, colours, lines, boxes,
/// symbols, wide cells, colour glyphs and the cursor.
fn sample() -> core_reducer::Screen {
    let cols = 24;
    let plain = Style {
        fg: Color::Default,
        bg: Color::Default,
        underline_color: Color::Default,
        underline: Underline::None,
        attrs: 0,
    };
    let styles = vec![
        (
            1,
            Style {
                attrs: Style::BOLD,
                fg: Color::Indexed(2),
                ..plain
            },
        ),
        (
            2,
            Style {
                attrs: Style::ITALIC,
                ..plain
            },
        ),
        (
            3,
            Style {
                underline: Underline::Curly,
                underline_color: Color::Rgb([255, 80, 80]),
                ..plain
            },
        ),
        (
            4,
            Style {
                bg: Color::Indexed(4),
                fg: Color::Indexed(15),
                ..plain
            },
        ),
        (
            5,
            Style {
                attrs: Style::FAINT | Style::STRIKETHROUGH,
                ..plain
            },
        ),
        (
            6,
            Style {
                attrs: Style::INVERSE,
                underline: Underline::Double,
                ..plain
            },
        ),
    ];
    let mut lines = vec![
        row(
            [styled("bold ", 1), styled("italic ", 2), styled("curly", 3)].concat(),
            cols,
        ),
        row(
            [styled(" bg ", 4), styled(" faint ", 5), styled("inv", 6)].concat(),
            cols,
        ),
        line("┌──┬──╮ ▁▂▃▄▅▆▇█ ░▒▓", cols),
        line("│ab│cd│ \u{e0b0}\u{e0b2}\u{e0b4} \u{f09b} \u{f0219}", cols),
        row(
            vec![
                cell("中", CellWidth::Wide, 0),
                cell("文", CellWidth::Wide, 0),
                cell(" ", CellWidth::Narrow, 0),
                cell("😀", CellWidth::Wide, 0),
                cell("👨\u{200D}👩\u{200D}👧", CellWidth::Wide, 0),
                cell("🇨🇳", CellWidth::Wide, 0),
                cell("❤\u{FE0F}", CellWidth::Wide, 0),
            ],
            cols,
        ),
        line("$ cargo test -- --nocapture", cols),
    ];
    lines[5].runs.truncate(cols as usize);
    let mut s = screen(lines, cols, styles);
    s.styles.insert(StyleId(0), plain);
    s.cursor.row = 5;
    s.cursor.col = 13;
    s.cursor.shape = CursorShape::Block;
    s
}

/// Images over the sample: a smooth gradient under the text (scaled down,
/// from a level), a small one enlarged past twice above it (nearest), and
/// a block standing in for one on its way, under the backgrounds.
fn images(cells: Cells) -> Vec<Shown> {
    let (w, h) = (320, 120);
    let gradient: Vec<u8> = (0..w * h)
        .flat_map(|i| {
            let (x, y) = (i % w, i / w);
            let byte = |v: u32| u8::try_from(v).unwrap();
            [byte(x * 4 / 5), byte(y * 2), 200, byte(128 + x * 2 / 5)]
        })
        .collect();
    let gradient = Arc::new(decode(&png(w, h, &gradient), 4096).unwrap());
    let small = [
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 128,
    ];
    let small = Arc::new(decode(&png(2, 2, &small), 4096).unwrap());
    let on = |mut d: core_schema::term::ImageDraw, (col, row, cols, rows): (u16, i32, u16, u16)| {
        d.x = i32::from(col) * 10;
        d.y = row * 20;
        d.width = u32::from(cols) * 10;
        d.height = u32::from(rows) * 20;
        d.clip = core_schema::term::CellRect {
            col,
            row,
            cols,
            rows,
        };
        place(&d, Window { row: 0, rows: 6 }, cells).unwrap()
    };
    let mut under = draw(w, h);
    under.key = core_schema::ids::ImageKey([1; 32]);
    under.layer = core_schema::term::ImageLayer::BelowText;
    let mut over = draw(2, 2);
    over.key = core_schema::ids::ImageKey([2; 32]);
    over.layer = core_schema::term::ImageLayer::AboveText;
    let mut waiting = draw(4, 4);
    waiting.key = core_schema::ids::ImageKey([3; 32]);
    waiting.layer = core_schema::term::ImageLayer::BelowBackground;
    vec![
        Shown {
            placed: on(under, (0, 1, 7, 2)),
            image_width: 320.0,
            look: Look::Bitmap(gradient),
        },
        Shown {
            placed: on(over, (19, 0, 4, 2)),
            image_width: 2.0,
            look: Look::Bitmap(small),
        },
        Shown {
            placed: on(waiting, (8, 2, 6, 2)),
            image_width: 4.0,
            look: Look::Block(crate::color::Rgba([200, 200, 255, 0x40])),
        },
    ]
}

/// A texture to draw into and read back.
fn target(gpu: &Gpu, (width, height): (u32, u32), format: wgpu::TextureFormat) -> wgpu::Texture {
    gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("target"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    })
}

fn fonts() -> Fonts {
    let fallback: Box<dyn Fallback> = match std::env::var("COLLIE_SYSTEM_FONTS") {
        Ok(dir) => Box::new(Dir::read(&dir)),
        Err(_) => Box::new(Nothing),
    };
    Fonts::new(&bundled(), fallback, 32).unwrap()
}

fn headless() -> Option<(wgpu::Device, wgpu::Queue)> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .ok()?;
    pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_limits:
            wgpu::Limits::downlevel_webgl2_defaults().using_resolution(adapter.limits()),
        ..wgpu::DeviceDescriptor::default()
    }))
    .ok()
}

fn write_png(path: &std::path::Path, w: u32, h: u32, rgba: &[u8]) {
    let file = std::fs::File::create(path).unwrap();
    let mut png = png::Encoder::new(std::io::BufWriter::new(file), w, h);
    png.set_color(png::ColorType::Rgba);
    png.set_depth(png::BitDepth::Eight);
    png.write_header().unwrap().write_image_data(rgba).unwrap();
}

#[test]
fn the_gpu_draws_what_the_cpu_draws() {
    let limits = AtlasLimits {
        side: 1024,
        masks: 4,
        colors: 2,
    };
    let mut fonts = fonts();
    let m = fonts.metrics;
    let mut raster = Raster::new();
    let mut atlas = Atlas::new(
        limits.side,
        limits.masks,
        limits.colors,
        (m.cell_w, m.cell_h),
    );
    let theme = theme();
    let s = sample();
    let mut layout = Layout::default();
    let overlay = Overlay {
        focused: true,
        blink_on: true,
        preedit: String::new(),
    };
    let changed = layout.build(
        crate::layout::Grid::live(&s),
        &overlay,
        &mut Tools {
            fonts: &mut fonts,
            raster: &mut raster,
            atlas: &mut atlas,
            theme: &theme,
        },
    );
    let uploads = atlas.take_uploads();
    let (w, h) = (
        u32::from(s.cols) * m.cell_w + 7,
        u32::from(s.rows) * m.cell_h + 5,
    );
    let shown = images(Cells {
        cell_w: m.cell_w,
        cell_h: m.cell_h,
        cols: s.cols,
        rows: u32::from(s.rows),
        px: s.cell_px,
    });
    let mut canvas = Canvas::new(w, h, limits.side);
    canvas.upload(&uploads);
    canvas.draw(
        &layout,
        None,
        (m.cell_h, Place::default()),
        theme.bg,
        &shown,
    );
    let cpu = canvas.picture.pixels.clone();
    if let Some(dir) = std::env::var_os("COLLIE_SNAPSHOT") {
        write_png(&std::path::Path::new(&dir).join("cpu.png"), w, h, &cpu);
    }

    let Some((device, queue)) = headless() else {
        assert!(
            std::env::var_os("COLLIE_REQUIRE_GPU").is_none(),
            "no GPU adapter, and one is required"
        );
        return;
    };
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let mut gpu = Gpu::new(device, queue, format, limits);
    gpu.upload(&uploads);
    gpu.write(&layout, &changed);
    let target = target(&gpu, (w, h), format);
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    gpu.draw(
        &view,
        (w, h),
        Transform {
            x: 0.0,
            y: 0.0,
            scale: 1.0,
        },
        theme.bg,
        &shown,
    );
    let pixels = read_back(&gpu, &target);
    if let Some(dir) = std::env::var_os("COLLIE_SNAPSHOT") {
        write_png(&std::path::Path::new(&dir).join("gpu.png"), w, h, &pixels);
    }
    let worst = cpu
        .iter()
        .zip(&pixels)
        .map(|(a, b)| a.abs_diff(*b))
        .max()
        .unwrap();
    let off = cpu
        .chunks(4)
        .zip(pixels.chunks(4))
        .filter(|(a, b)| a.iter().zip(*b).any(|(x, y)| x.abs_diff(*y) > 2))
        .count();
    assert!(
        off == 0,
        "{off} pixels differ by more than 2 (worst {worst})"
    );
}
