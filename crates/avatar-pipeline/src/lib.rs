//! Avatar offline proof pipeline.
//!
//! Builds backend-neutral control exports, renders deterministic RGBA
//! portrait sequences from registered atlases, proves private assets remain
//! isolated, and validates cryptographically bound proof media.

pub mod asset_guard;
pub mod controls;
pub mod eye_validation;
pub mod proof;
pub mod sequence;
