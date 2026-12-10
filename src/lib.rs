//! o2mania-rs core.
//!
//! Pure-Rust, dependency-light implementation of the O2Jam formats and the
//! rhythm-game logic. Windowing/audio live behind the `game` feature, so the
//! parser and tests also build on a headless machine:
//!
//! ```text
//! cargo test --no-default-features
//! ```

pub mod binary;
pub mod chart;
pub mod config;
pub mod error;
pub mod judge;
pub mod ojn;
pub mod ojm;
pub mod rearrange;
pub mod songdb;

#[cfg(feature = "game")]
pub mod audio;
#[cfg(feature = "game")]
pub mod game;
#[cfg(feature = "game")]
pub mod render;

pub use chart::{Chart, Note, NoteKind};
pub use error::{Error, Result};
pub use judge::{JudgeWindows, Judgement, ScoreBoard};
pub use ojn::{Difficulty, OjnFile};
pub use ojm::{M30Mode, SampleBank};
pub use songdb::SongEntry;
