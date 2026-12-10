//! A tiny RGBA colour. The old renderer borrowed macroquad's `Color`; now that
//! rendering is wgpu, the colour type belongs to the project. Same `Color::new`
//! signature, so `skin.rs` keeps working unchanged.

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    pub const WHITE: Color = Color::new(1.0, 1.0, 1.0, 1.0);

    pub fn to_array(self) -> [f32; 4] {
        [self.r, self.g, self.b, self.a]
    }

    pub fn with_alpha(self, a: f32) -> Color {
        Color::new(self.r, self.g, self.b, a)
    }
}
