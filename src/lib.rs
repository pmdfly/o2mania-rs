//! o2mania-rs core.
//!
//! Pure-Rust, dependency-light implementation of the O2Jam formats and the
//! rhythm-game logic. Windowing, wgpu rendering and audio are behind the
//! `game` feature, so the parser and tests also build on a headless machine:
//!
//! ```text
//! cargo test --no-default-features
//! ```

pub mod binary;
pub mod bms;
pub mod bmson;
pub mod chart;
pub mod config;
pub mod djmax;
pub mod djmax_bga;
pub mod error;
pub mod filter;
pub mod judge;
pub mod keys;
pub mod library;
pub mod midi;
pub mod ojn;
pub mod ojm;
pub mod pak;
pub mod rearrange;
pub mod settings;
pub mod songdb;
pub mod vos;

#[cfg(feature = "game")]
pub mod color;
#[cfg(feature = "game")]
pub mod draw;
#[cfg(feature = "game")]
pub mod audio;
#[cfg(feature = "game")]
pub mod game;
#[cfg(feature = "game")]
pub mod gfx;
#[cfg(feature = "game")]
pub mod render;
#[cfg(feature = "game")]
pub mod skin;
#[cfg(all(feature = "game", windows))]
pub mod video;
#[cfg(all(feature = "game", windows))]
pub mod wma;

pub use bms::BmsFile;
pub use chart::{Chart, Note, NoteKind};
pub use error::{Error, Result};
pub use judge::{JudgeDifficulty, JudgeMode, JudgeRule, Judgement, ScoreBoard, MISS};
pub use ojn::{Difficulty, OjnFile};
pub use ojm::{M30Mode, SampleBank};
pub use songdb::SongEntry;
