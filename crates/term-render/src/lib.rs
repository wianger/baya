//! Draws a terminal's screen (design §9): shaping with harfrust, glyphs
//! rasterised by vello into R8 and RGBA atlas pages, and the screen's quads
//! drawn by wgpu (Vulkan, then GLES) or, failing both, on the CPU.

mod atlas;
mod boxes;
pub mod color;
mod cpu;
pub mod font;
mod gpu;
mod gpu_image;
pub mod image;
mod layout;
mod raster;
mod renderer;
mod scroll;
mod view;

pub use atlas::AtlasStats;
pub use color::{Rgb, Theme};
pub use cpu::Picture;
pub use font::{BadFont, Bundled, Fallback, FontData, FontFile, SystemFont};
pub use layout::Overlay;
pub use renderer::{
    Backend, Diagnostics, Events, Failure, NativeWindow, Renderer, Settings, Window,
};
/// The window handle traits a [`NativeWindow`] implements.
pub use wgpu::rwh;

#[cfg(test)]
mod tests;
