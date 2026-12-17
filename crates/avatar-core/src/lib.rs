//! Avatar engine core: character packages, control timelines, and the
//! deterministic smooth facial animation engine.
//!
//! This crate is backend-neutral. It converts one validated speech-control
//! timeline plus one isolated character package into per-frame normalized rig
//! controls that any render backend can consume, and it proves the integrity
//! of every input through canonical content hashes.

pub mod animation;
pub mod canonical;
pub mod character;
pub mod eyes;
pub mod hash;

pub use animation::{
    canonical_timeline_sha256, load_timeline, AnimationEngine, AnimationEngineError,
    AnimationFrame, HeadControls, HeadMotionConfig, MouthControls, MouthMotionConfig,
    SpeechEvent, ENGINE_VERSION, MOUTH_CONTROL_NAMES, SUPPORTED_VISEMES,
};
pub use canonical::{
    canonical_json, canonical_json_without_key, canonical_sha256, canonical_sha256_without_key,
};
pub use character::{
    discover_character_packages, load_character_package, validate_character_id,
    CharacterPackage, CharacterPackageError,
};
pub use eyes::{
    BlinkEvent, EyeControls, EyeMotionConfig, EyeMotionEngine, EyeMotionError, FixationTarget,
    ProsodyCue, SemanticCue,
};
pub use hash::{sha256_file, sha256_hex};
