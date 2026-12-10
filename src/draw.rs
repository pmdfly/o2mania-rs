//! The scene description. `render.rs` produces these commands; `gfx.rs` turns
//! them into instanced quads on the GPU. Keeping the two apart means the layout
//! logic does not depend on a windowing or GPU API.

use crate::color::Color;

pub enum Draw {
    Clear(Color),
    Rect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        color: Color,
    },
    Line {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        thickness: f32,
        color: Color,
    },
    Text {
        text: String,
        x: f32,
        y: f32,
        size: f32,
        color: Color,
    },
    Center {
        text: String,
        y: f32,
        size: f32,
        color: Color,
    },
    /// Draw the current song's OJN cover full-screen, with the given opacity.
    Bga {
        alpha: f32,
    },
}

pub type Frame = Vec<Draw>;

/// Decoded OJN cover, kept as raw RGBA so it can be uploaded into the wgpu
/// atlas. `Arc` lets the renderer detect a song change with a pointer compare.
pub struct BgaImage {
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
}

/// Screen size handed to the scene builder so it never queries a window API.
#[derive(Debug, Clone, Copy)]
pub struct Viewport {
    pub w: f32,
    pub h: f32,
}
