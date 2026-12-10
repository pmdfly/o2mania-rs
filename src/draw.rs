//! The scene description. `render.rs` produces these commands; `gfx.rs` turns
//! them into instanced quads on the GPU. Keeping the two apart means the layout
//! logic does not depend on a windowing or GPU API.

use crate::color::Color;
use std::sync::Arc;

/// One decoded song cover, kept so `gfx.rs` can upload it into the atlas once
/// and reuse the UVs on later frames. `Missing` is cached too, otherwise a
/// chart without a cover would be re-decoded every single frame.
pub enum CoverState {
    Pending,
    Missing,
    Ready(Arc<BgaImage>),
}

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
    /// Draw song `song`'s cover into a square of `size` pixels. The renderer
    /// letterboxes non-square covers instead of stretching them.
    Cover {
        song: usize,
        x: f32,
        y: f32,
        size: f32,
    },
}

pub type Frame = Vec<Draw>;

/// A clickable rectangle produced by `render.rs` while it draws the scene.
/// Keeping the hit regions next to the drawing code means the two can never
/// drift apart (no second layout table to keep in sync).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Click a song row: toggle its checkbox membership and move the focus.
    ToggleSong(usize),
    PlaySong(usize),
    /// Start the song with the program playing the chart automatically.
    /// `usize::MAX` means the currently selected song.
    AutoPlay(usize),
    PrevDifficulty,
    NextDifficulty,
    SpeedDown,
    SpeedUp,
    SpeedCustom,
    OpenLibraries,
    OpenSettings,
    ClosePanel,
    SelectLibrary(usize),
    AddLibrary,
    RenameLibrary(usize),
    ToggleLibrary(usize),
    DeleteLibrary(usize),
    BrowseSelect(usize),
    BrowseUp,
    BrowseAdd,
    RenameConfirm,
    RenameCancel,
    OffsetDown,
    OffsetUp,
    VolumeDown,
    VolumeUp,
    /// Click on a slider track: value is the fraction across it, in 0..1000.
    OffsetTrack(u16),
    VolumeTrack(u16),
    SpeedEditConfirm,
    SpeedEditCancel,
    /// Song-select filters. All of them are simple cyclic / stepped buttons.
    ToggleDifficulty(u8),
    LevelMinDown,
    LevelMinUp,
    LevelMaxDown,
    LevelMaxUp,
    FilterLibrary,
    SearchMode,
    FocusSearch,
    ClearFilters,
    /// Check every song that passes the current filter.
    SelectAllVisible,
    ClearSelection,
    /// Cycle the list cover size: 40 / 80 / 150 px.
    CycleCoverSize,
    /// Paused play screen: a mouse-only player must be able to leave a song.
    Resume,
    BackToSelect,
    /// Swallows a click on a modal backdrop so it cannot reach the UI below.
    Noop,
}

#[derive(Debug, Clone, Copy)]
pub struct Hit {
    /// x, y, w, h in viewport pixels (same space as `Draw::Rect`).
    pub rect: [f32; 4],
    pub action: Action,
}

impl Hit {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        let [rx, ry, w, h] = self.rect;
        x >= rx && x <= rx + w && y >= ry && y <= ry + h
    }
}

pub struct Scene {
    pub draws: Frame,
    pub hits: Vec<Hit>,
}

/// Later hits are drawn on top, so search backwards.
pub fn hit_at(hits: &[Hit], x: f32, y: f32) -> Option<Action> {
    hits.iter().rev().find(|h| h.contains(x, y)).map(|h| h.action)
}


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
