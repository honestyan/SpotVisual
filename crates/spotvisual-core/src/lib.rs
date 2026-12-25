//! Core SpotVisual types. This crate has no IO, network, GPU or async runtime
//! dependencies so every piece of timing and composition logic is unit-testable.

pub mod clock;
pub mod compose;
pub mod cover;
pub mod hash;
pub mod lyrics;
pub mod model;
pub mod picture;
pub mod planner;
pub mod taps;
pub mod timeline;
pub mod topology;

pub use model::*;
