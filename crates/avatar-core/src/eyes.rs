//! Deterministic, character-agnostic eye performance controls.
//!
//! The engine is evaluated from absolute time, rather than advanced by
//! mutable frame state. Sampling the same timestamp therefore returns the
//! same controls regardless of frame rate, chunk size, call order, or skipped
//! frames. It emits normalized rig controls only; character-specific
//! geometry maps those controls to iris, eyelid, and corrective shapes.
//!
//! Prosody is deliberately restricted to numeric performance cues. Semantic
//! tags are passed through as metadata and have no implicit emotional
//! mapping. A tag changes motion only when its cue also supplies explicit
//! numeric directives.

use serde::ser::SerializeStruct;
use serde::{Deserialize, Serialize};

use crate::hash::{eye_signed, eye_unit, HashKey};

/// Errors raised when an eye-motion contract is unsafe or ambiguous.
#[derive(Debug)]
pub struct EyeMotionError(pub String);

impl std::fmt::Display for EyeMotionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

impl std::error::Error for EyeMotionError {}

const EPSILON: f64 = 1.0e-9;

fn cue_id_pattern() -> &'static regex::Regex {
    static PATTERN: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    PATTERN.get_or_init(|| {
        regex::Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._:-]{0,95}$").expect("valid cue pattern")
    })
}

fn finite(name: &str, value: f64) -> Result<f64, EyeMotionError> {
    if value.is_finite() {
        return Ok(value);
    }
    Err(EyeMotionError(format!("{name} must be finite")))
}

fn range(name: &str, value: f64, minimum: f64, maximum: f64) -> Result<f64, EyeMotionError> {
    let value = finite(name, value)?;
    if value < minimum || value > maximum {
        return Err(EyeMotionError(format!(
            "{name} must be in [{minimum}, {maximum}]"
        )));
    }
    Ok(value)
}

fn clamp(value: f64, minimum: f64, maximum: f64) -> f64 {
    value.max(minimum).min(maximum)
}

fn smootherstep(value: f64) -> f64 {
    let x = clamp(value, 0.0, 1.0);
    x * x * x * (x * (x * 6.0 - 15.0) + 10.0)
}

fn mix(first: f64, second: f64, amount: f64) -> f64 {
    first + (second - first) * amount
}

/// Normalized eye-performance tuning shared by every character rig.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EyeMotionConfig {
    pub gaze_horizontal_limit: f64,
    pub gaze_vertical_limit: f64,
    pub iris_safe_margin: f64,
    pub max_vergence: f64,
    pub far_convergence: f64,
    pub near_convergence: f64,

    pub fixation_period_s: f64,
    pub fixation_transition_s: f64,
    pub fixation_horizontal_range: f64,
    pub fixation_vertical_range: f64,
    pub silent_gaze_scale: f64,

    pub drift_amplitude: f64,
    pub drift_period_s: f64,
    pub micro_saccade_interval_s: f64,
    pub micro_saccade_duration_s: f64,
    pub micro_saccade_amplitude: f64,
    pub eye_asymmetry: f64,
    pub silent_micro_scale: f64,

    pub vertical_lid_follow: f64,
    pub neutral_upper_lid: f64,
    pub neutral_lower_lid: f64,

    pub automatic_blink_interval_s: f64,
    pub blink_close_min_s: f64,
    pub blink_close_max_s: f64,
    pub blink_hold_min_s: f64,
    pub blink_hold_max_s: f64,
    pub blink_open_min_s: f64,
    pub blink_open_max_s: f64,
    pub blink_asymmetry_max_s: f64,
    pub blink_depth_asymmetry: f64,
    pub partial_blink_probability: f64,
    pub partial_blink_depth_min: f64,
    pub partial_blink_depth_max: f64,
    pub full_blink_depth_min: f64,
    pub full_blink_depth_max: f64,
}

impl Default for EyeMotionConfig {
    fn default() -> Self {
        Self {
            gaze_horizontal_limit: 0.46,
            gaze_vertical_limit: 0.34,
            iris_safe_margin: 0.94,
            max_vergence: 0.080,
            far_convergence: 0.004,
            near_convergence: 0.036,

            fixation_period_s: 1.80,
            fixation_transition_s: 0.16,
            fixation_horizontal_range: 0.22,
            fixation_vertical_range: 0.13,
            silent_gaze_scale: 0.22,

            drift_amplitude: 0.010,
            drift_period_s: 2.80,
            micro_saccade_interval_s: 0.46,
            micro_saccade_duration_s: 0.115,
            micro_saccade_amplitude: 0.018,
            eye_asymmetry: 0.004,
            silent_micro_scale: 0.32,

            vertical_lid_follow: 0.42,
            neutral_upper_lid: 0.080,
            neutral_lower_lid: 0.035,

            automatic_blink_interval_s: 3.45,
            blink_close_min_s: 0.065,
            blink_close_max_s: 0.105,
            blink_hold_min_s: 0.012,
            blink_hold_max_s: 0.045,
            blink_open_min_s: 0.095,
            blink_open_max_s: 0.155,
            blink_asymmetry_max_s: 0.022,
            blink_depth_asymmetry: 0.045,
            partial_blink_probability: 0.22,
            partial_blink_depth_min: 0.38,
            partial_blink_depth_max: 0.67,
            full_blink_depth_min: 0.90,
            full_blink_depth_max: 1.00,
        }
    }
}

impl EyeMotionConfig {
    /// Validate the normalized ranges and cross-field budgets.
    pub fn validate(&self) -> Result<(), EyeMotionError> {
        for name in [
            "gaze_horizontal_limit",
            "gaze_vertical_limit",
            "iris_safe_margin",
            "max_vergence",
            "fixation_horizontal_range",
            "fixation_vertical_range",
            "silent_gaze_scale",
            "drift_amplitude",
            "micro_saccade_amplitude",
            "eye_asymmetry",
            "silent_micro_scale",
            "vertical_lid_follow",
            "neutral_upper_lid",
            "neutral_lower_lid",
            "blink_depth_asymmetry",
            "partial_blink_probability",
            "partial_blink_depth_min",
            "partial_blink_depth_max",
            "full_blink_depth_min",
            "full_blink_depth_max",
        ] {
            range(name, self.field(name), 0.0, 1.0)?;
        }
        for name in [
            "gaze_horizontal_limit",
            "gaze_vertical_limit",
            "iris_safe_margin",
            "max_vergence",
        ] {
            if self.field(name) <= 0.0 {
                return Err(EyeMotionError(format!("{name} must be positive")));
            }
        }
        for name in [
            "far_convergence",
            "near_convergence",
            "fixation_period_s",
            "fixation_transition_s",
            "drift_period_s",
            "micro_saccade_interval_s",
            "micro_saccade_duration_s",
            "automatic_blink_interval_s",
            "blink_close_min_s",
            "blink_close_max_s",
            "blink_hold_min_s",
            "blink_hold_max_s",
            "blink_open_min_s",
            "blink_open_max_s",
            "blink_asymmetry_max_s",
        ] {
            if finite(name, self.field(name))? < 0.0 {
                return Err(EyeMotionError(format!("{name} must be non-negative")));
            }
        }
        if self.fixation_period_s <= 0.0 || self.drift_period_s <= 0.0 {
            return Err(EyeMotionError(
                "fixation_period_s and drift_period_s must be positive".to_string(),
            ));
        }
        if self.micro_saccade_interval_s <= 0.0 || self.micro_saccade_duration_s <= 0.0 {
            return Err(EyeMotionError(
                "micro-saccade timing must be positive".to_string(),
            ));
        }
        if self.automatic_blink_interval_s <= 0.0 {
            return Err(EyeMotionError(
                "automatic_blink_interval_s must be positive".to_string(),
            ));
        }
        if self.fixation_transition_s >= self.fixation_period_s {
            return Err(EyeMotionError(
                "fixation_transition_s must be shorter than fixation_period_s".to_string(),
            ));
        }
        if self.near_convergence < self.far_convergence {
            return Err(EyeMotionError(
                "near_convergence must not be smaller than far_convergence".to_string(),
            ));
        }
        if 2.0 * self.near_convergence > self.max_vergence + EPSILON {
            return Err(EyeMotionError(
                "near convergence exceeds the safe vergence budget".to_string(),
            ));
        }
        for (minimum, maximum, label) in [
            (self.blink_close_min_s, self.blink_close_max_s, "blink close"),
            (self.blink_hold_min_s, self.blink_hold_max_s, "blink hold"),
            (self.blink_open_min_s, self.blink_open_max_s, "blink open"),
            (
                self.partial_blink_depth_min,
                self.partial_blink_depth_max,
                "partial blink depth",
            ),
            (
                self.full_blink_depth_min,
                self.full_blink_depth_max,
                "full blink depth",
            ),
        ] {
            if maximum < minimum {
                return Err(EyeMotionError(format!(
                    "{label} maximum must not be smaller than minimum"
                )));
            }
        }
        if self.partial_blink_depth_max >= self.full_blink_depth_min {
            return Err(EyeMotionError(
                "partial and full blink depth ranges must not overlap".to_string(),
            ));
        }
        Ok(())
    }

    fn field(&self, name: &str) -> f64 {
        match name {
            "gaze_horizontal_limit" => self.gaze_horizontal_limit,
            "gaze_vertical_limit" => self.gaze_vertical_limit,
            "iris_safe_margin" => self.iris_safe_margin,
            "max_vergence" => self.max_vergence,
            "far_convergence" => self.far_convergence,
            "near_convergence" => self.near_convergence,
            "fixation_period_s" => self.fixation_period_s,
            "fixation_transition_s" => self.fixation_transition_s,
            "fixation_horizontal_range" => self.fixation_horizontal_range,
            "fixation_vertical_range" => self.fixation_vertical_range,
            "silent_gaze_scale" => self.silent_gaze_scale,
            "drift_amplitude" => self.drift_amplitude,
            "drift_period_s" => self.drift_period_s,
            "micro_saccade_interval_s" => self.micro_saccade_interval_s,
            "micro_saccade_duration_s" => self.micro_saccade_duration_s,
            "micro_saccade_amplitude" => self.micro_saccade_amplitude,
            "eye_asymmetry" => self.eye_asymmetry,
            "silent_micro_scale" => self.silent_micro_scale,
            "vertical_lid_follow" => self.vertical_lid_follow,
            "neutral_upper_lid" => self.neutral_upper_lid,
            "neutral_lower_lid" => self.neutral_lower_lid,
            "automatic_blink_interval_s" => self.automatic_blink_interval_s,
            "blink_close_min_s" => self.blink_close_min_s,
            "blink_close_max_s" => self.blink_close_max_s,
            "blink_hold_min_s" => self.blink_hold_min_s,
            "blink_hold_max_s" => self.blink_hold_max_s,
            "blink_open_min_s" => self.blink_open_min_s,
            "blink_open_max_s" => self.blink_open_max_s,
            "blink_asymmetry_max_s" => self.blink_asymmetry_max_s,
            "blink_depth_asymmetry" => self.blink_depth_asymmetry,
            "partial_blink_probability" => self.partial_blink_probability,
            "partial_blink_depth_min" => self.partial_blink_depth_min,
            "partial_blink_depth_max" => self.partial_blink_depth_max,
            "full_blink_depth_min" => self.full_blink_depth_min,
            "full_blink_depth_max" => self.full_blink_depth_max,
            _ => unreachable!("validated field names only"),
        }
    }
}

/// An explicit target in normalized screen space.
///
/// `depth` is normalized from far (0) to near (1). Per-eye biases allow
/// calibrated independent motion while the final safety pass still limits
/// vergence and keeps both irises inside their registered apertures.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FixationTarget {
    pub fixation_id: String,
    pub start_s: f64,
    pub end_s: f64,
    pub x: f64,
    pub y: f64,
    pub depth: f64,
    pub left_bias_x: f64,
    pub left_bias_y: f64,
    pub right_bias_x: f64,
    pub right_bias_y: f64,
}

impl Default for FixationTarget {
    fn default() -> Self {
        Self {
            fixation_id: String::new(),
            start_s: 0.0,
            end_s: 0.0,
            x: 0.0,
            y: 0.0,
            depth: 0.25,
            left_bias_x: 0.0,
            left_bias_y: 0.0,
            right_bias_x: 0.0,
            right_bias_y: 0.0,
        }
    }
}

impl FixationTarget {
    pub fn validate(&self) -> Result<(), EyeMotionError> {
        if !cue_id_pattern().is_match(&self.fixation_id) {
            return Err(EyeMotionError(
                "fixation_id must be a compact stable identifier".to_string(),
            ));
        }
        range("fixation start_s", self.start_s, 0.0, f64::INFINITY)?;
        range("fixation end_s", self.end_s, 0.0, f64::INFINITY)?;
        if self.end_s <= self.start_s {
            return Err(EyeMotionError(
                "fixation end_s must be greater than start_s".to_string(),
            ));
        }
        range("fixation x", self.x, -1.0, 1.0)?;
        range("fixation y", self.y, -1.0, 1.0)?;
        range("fixation depth", self.depth, 0.0, 1.0)?;
        for (name, value) in [
            ("left_bias_x", self.left_bias_x),
            ("left_bias_y", self.left_bias_y),
            ("right_bias_x", self.right_bias_x),
            ("right_bias_y", self.right_bias_y),
        ] {
            range(&format!("fixation {name}"), value, -0.25, 0.25)?;
        }
        Ok(())
    }
}

/// Time-bounded numeric delivery cues; no emotional state is inferred.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProsodyCue {
    pub start_s: f64,
    pub end_s: f64,
    pub speech_intensity: f64,
    pub emphasis: f64,
    pub phrase_boundary: f64,
    pub blink_opportunity: f64,
}

impl Default for ProsodyCue {
    fn default() -> Self {
        Self {
            start_s: 0.0,
            end_s: 0.0,
            speech_intensity: 0.0,
            emphasis: 0.0,
            phrase_boundary: 0.0,
            blink_opportunity: 0.0,
        }
    }
}

impl ProsodyCue {
    pub fn validate(&self) -> Result<(), EyeMotionError> {
        range("prosody start_s", self.start_s, 0.0, f64::INFINITY)?;
        range("prosody end_s", self.end_s, 0.0, f64::INFINITY)?;
        if self.end_s <= self.start_s {
            return Err(EyeMotionError(
                "prosody end_s must be greater than start_s".to_string(),
            ));
        }
        for (name, value) in [
            ("speech_intensity", self.speech_intensity),
            ("emphasis", self.emphasis),
            ("phrase_boundary", self.phrase_boundary),
            ("blink_opportunity", self.blink_opportunity),
        ] {
            range(&format!("prosody {name}"), value, 0.0, 1.0)?;
        }
        Ok(())
    }
}

/// Explicit semantic metadata plus optional authored numeric directives.
///
/// The engine never maps `tag` to an emotion or expression. Two tags with
/// identical numeric directives produce identical numeric controls.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SemanticCue {
    pub tag: String,
    pub start_s: f64,
    pub end_s: f64,
    pub gaze_bias_x: f64,
    pub gaze_bias_y: f64,
    pub left_gaze_bias_x: f64,
    pub left_gaze_bias_y: f64,
    pub right_gaze_bias_x: f64,
    pub right_gaze_bias_y: f64,
    pub lid_bias: f64,
}

impl Default for SemanticCue {
    fn default() -> Self {
        Self {
            tag: String::new(),
            start_s: 0.0,
            end_s: 0.0,
            gaze_bias_x: 0.0,
            gaze_bias_y: 0.0,
            left_gaze_bias_x: 0.0,
            left_gaze_bias_y: 0.0,
            right_gaze_bias_x: 0.0,
            right_gaze_bias_y: 0.0,
            lid_bias: 0.0,
        }
    }
}

impl SemanticCue {
    pub fn validate(&self) -> Result<(), EyeMotionError> {
        if !cue_id_pattern().is_match(&self.tag) {
            return Err(EyeMotionError(
                "semantic tag must be a compact explicit identifier".to_string(),
            ));
        }
        range("semantic start_s", self.start_s, 0.0, f64::INFINITY)?;
        range("semantic end_s", self.end_s, 0.0, f64::INFINITY)?;
        if self.end_s <= self.start_s {
            return Err(EyeMotionError(
                "semantic end_s must be greater than start_s".to_string(),
            ));
        }
        for (name, value) in [
            ("gaze_bias_x", self.gaze_bias_x),
            ("gaze_bias_y", self.gaze_bias_y),
            ("left_gaze_bias_x", self.left_gaze_bias_x),
            ("left_gaze_bias_y", self.left_gaze_bias_y),
            ("right_gaze_bias_x", self.right_gaze_bias_x),
            ("right_gaze_bias_y", self.right_gaze_bias_y),
            ("lid_bias", self.lid_bias),
        ] {
            range(&format!("semantic {name}"), value, -1.0, 1.0)?;
        }
        Ok(())
    }
}

/// One blink performance event with independent left and right timing.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BlinkEvent {
    pub event_id: String,
    pub left_start_s: f64,
    pub right_start_s: f64,
    pub close_s: f64,
    pub hold_s: f64,
    pub open_s: f64,
    pub left_depth: f64,
    pub right_depth: f64,
    pub partial: bool,
    pub authored: bool,
}

impl BlinkEvent {
    pub fn end_s(&self) -> f64 {
        self.left_start_s.max(self.right_start_s) + self.close_s + self.hold_s + self.open_s
    }
}

/// One immutable, normalized eye-control sample.
#[derive(Debug, Clone, PartialEq)]
pub struct EyeControls {
    pub time_seconds: f64,
    pub left_gaze_x: f64,
    pub left_gaze_y: f64,
    pub right_gaze_x: f64,
    pub right_gaze_y: f64,
    pub left_blink: f64,
    pub right_blink: f64,
    pub left_lid_follow: f64,
    pub right_lid_follow: f64,
    pub left_upper_lid: f64,
    pub right_upper_lid: f64,
    pub left_lower_lid: f64,
    pub right_lower_lid: f64,
    pub convergence: f64,
    pub fixation_id: String,
    pub fixation_phase: f64,
    pub speech_intensity: f64,
    pub emphasis: f64,
    pub active_semantic_tags: Vec<String>,
}

impl Serialize for EyeControls {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut state = serializer.serialize_struct("EyeControls", 19)?;
        state.serialize_field("time_seconds", &self.time_seconds)?;
        state.serialize_field("left_gaze_x", &self.left_gaze_x)?;
        state.serialize_field("left_gaze_y", &self.left_gaze_y)?;
        state.serialize_field("right_gaze_x", &self.right_gaze_x)?;
        state.serialize_field("right_gaze_y", &self.right_gaze_y)?;
        state.serialize_field("left_blink", &self.left_blink)?;
        state.serialize_field("right_blink", &self.right_blink)?;
        state.serialize_field("left_lid_follow", &self.left_lid_follow)?;
        state.serialize_field("right_lid_follow", &self.right_lid_follow)?;
        state.serialize_field("left_upper_lid", &self.left_upper_lid)?;
        state.serialize_field("right_upper_lid", &self.right_upper_lid)?;
        state.serialize_field("left_lower_lid", &self.left_lower_lid)?;
        state.serialize_field("right_lower_lid", &self.right_lower_lid)?;
        state.serialize_field("convergence", &self.convergence)?;
        state.serialize_field("fixation_id", &self.fixation_id)?;
        state.serialize_field("fixation_phase", &self.fixation_phase)?;
        state.serialize_field("speech_intensity", &self.speech_intensity)?;
        state.serialize_field("emphasis", &self.emphasis)?;
        state.serialize_field("active_semantic_tags", &self.active_semantic_tags)?;
        state.end()
    }
}

#[derive(Debug, Clone)]
struct Fixation {
    fixation_id: String,
    x: f64,
    y: f64,
    depth: f64,
    left_bias_x: f64,
    left_bias_y: f64,
    right_bias_x: f64,
    right_bias_y: f64,
    phase: f64,
    explicit: bool,
}

#[derive(Debug, Clone, Default)]
struct SemanticState {
    gaze_bias_x: f64,
    gaze_bias_y: f64,
    left_gaze_bias_x: f64,
    left_gaze_bias_y: f64,
    right_gaze_bias_x: f64,
    right_gaze_bias_y: f64,
    lid_bias: f64,
    tags: Vec<String>,
}

/// Evaluate deterministic eye controls on the audio/sample clock.
#[derive(Debug, Clone)]
pub struct EyeMotionEngine {
    config: EyeMotionConfig,
    seed: u64,
    fixation_targets: Vec<FixationTarget>,
    prosody_cues: Vec<ProsodyCue>,
    semantic_cues: Vec<SemanticCue>,
}

impl EyeMotionEngine {
    /// Build an engine; cues are sorted exactly as the contract requires and
    /// every cue is validated before use.
    pub fn new(
        config: EyeMotionConfig,
        seed: u64,
        fixation_targets: Vec<FixationTarget>,
        prosody_cues: Vec<ProsodyCue>,
        semantic_cues: Vec<SemanticCue>,
    ) -> Result<Self, EyeMotionError> {
        if seed >= 1 << 63 {
            return Err(EyeMotionError(
                "seed must be an integer in [0, 2^63)".to_string(),
            ));
        }
        config.validate()?;
        for target in &fixation_targets {
            target.validate()?;
        }
        for cue in &prosody_cues {
            cue.validate()?;
        }
        for cue in &semantic_cues {
            cue.validate()?;
        }
        let mut fixation_targets = fixation_targets;
        fixation_targets.sort_by(|a, b| {
            a.start_s
                .total_cmp(&b.start_s)
                .then(a.end_s.total_cmp(&b.end_s))
        });
        let mut prosody_cues = prosody_cues;
        prosody_cues.sort_by(|a, b| {
            a.start_s
                .total_cmp(&b.start_s)
                .then(a.end_s.total_cmp(&b.end_s))
        });
        let mut semantic_cues = semantic_cues;
        semantic_cues.sort_by(|a, b| {
            a.start_s
                .total_cmp(&b.start_s)
                .then(a.end_s.total_cmp(&b.end_s))
                .then(a.tag.cmp(&b.tag))
        });
        let engine = Self {
            config,
            seed,
            fixation_targets,
            prosody_cues,
            semantic_cues,
        };
        engine.validate_fixations()?;
        Ok(engine)
    }

    pub fn config(&self) -> &EyeMotionConfig {
        &self.config
    }

    pub fn seed(&self) -> u64 {
        self.seed
    }

    fn validate_fixations(&self) -> Result<(), EyeMotionError> {
        let mut previous: Option<&FixationTarget> = None;
        let mut identifiers = std::collections::HashSet::new();
        for cue in &self.fixation_targets {
            if !identifiers.insert(cue.fixation_id.clone()) {
                return Err(EyeMotionError(format!(
                    "duplicate fixation id: {}",
                    cue.fixation_id
                )));
            }
            if let Some(previous) = previous {
                if cue.start_s < previous.end_s - EPSILON {
                    return Err(EyeMotionError(
                        "explicit fixation targets must not overlap".to_string(),
                    ));
                }
            }
            previous = Some(cue);
        }
        Ok(())
    }

    /// Return one immutable control sample for an absolute timestamp.
    pub fn sample(
        &self,
        time_seconds: f64,
        speech_intensity: f64,
        emphasis: f64,
        explicit_blink_times: &[f64],
    ) -> Result<EyeControls, EyeMotionError> {
        let timestamp = range("time_seconds", time_seconds, 0.0, f64::INFINITY)?;
        let direct_speech = range("speech_intensity", speech_intensity, 0.0, 1.0)?;
        let direct_emphasis = range("emphasis", emphasis, 0.0, 1.0)?;
        let authored_blinks = self.normalize_blink_times(explicit_blink_times)?;
        let (speech, emphasis_value, phrase_boundary, blink_opportunity) =
            self.prosody_state(timestamp, direct_speech, direct_emphasis);
        let semantic = self.semantic_state(timestamp);
        let fixation = self.fixation(timestamp)?;

        let mut activity_scale =
            self.config.silent_gaze_scale + (1.0 - self.config.silent_gaze_scale) * speech;
        if fixation.explicit {
            activity_scale = 1.0;
        }
        activity_scale *= 1.0 + 0.10 * emphasis_value;
        let common_x = fixation.x * activity_scale + semantic.gaze_bias_x;
        let common_y = fixation.y * activity_scale + semantic.gaze_bias_y;

        let mut drift_scale =
            self.config.silent_micro_scale + (1.0 - self.config.silent_micro_scale) * speech;
        drift_scale *= 1.0 + 0.18 * emphasis_value;
        let (common_drift_x, common_drift_y, left_drift, right_drift) = self.drift(timestamp);
        let micro = self.micro_saccade(timestamp);

        let convergence_offset = mix(
            self.config.far_convergence,
            self.config.near_convergence,
            fixation.depth,
        );
        let left_x = common_x
            - convergence_offset
            + fixation.left_bias_x
            + semantic.left_gaze_bias_x
            + drift_scale * (common_drift_x + left_drift.0 + micro.0);
        let right_x = common_x
            + convergence_offset
            + fixation.right_bias_x
            + semantic.right_gaze_bias_x
            + drift_scale * (common_drift_x + right_drift.0 + micro.2);
        let left_y = common_y
            + fixation.left_bias_y
            + semantic.left_gaze_bias_y
            + drift_scale * (common_drift_y + left_drift.1 + micro.1);
        let right_y = common_y
            + fixation.right_bias_y
            + semantic.right_gaze_bias_y
            + drift_scale * (common_drift_y + right_drift.1 + micro.3);
        let (left_x, left_y, right_x, right_y) =
            self.constrain_gaze_pair(left_x, left_y, right_x, right_y);

        let events = self.blink_events(
            (timestamp - 0.45).max(0.0),
            timestamp + 0.45,
            &authored_blinks,
        )?;
        let (mut left_blink, mut right_blink) = self.blink_values(timestamp, &events);
        let automatic_scale = 1.0
            + 0.12 * phrase_boundary.max(blink_opportunity)
            - 0.08 * emphasis_value;
        let authored_active = events.iter().any(|event| {
            event.authored && Self::event_active(timestamp, event)
        });
        if !authored_active {
            left_blink = clamp(left_blink * automatic_scale, 0.0, 1.0);
            right_blink = clamp(right_blink * automatic_scale, 0.0, 1.0);
        }

        let left_follow = clamp(
            (left_y / self.config.gaze_vertical_limit) * self.config.vertical_lid_follow
                + semantic.lid_bias,
            -1.0,
            1.0,
        );
        let right_follow = clamp(
            (right_y / self.config.gaze_vertical_limit) * self.config.vertical_lid_follow
                + semantic.lid_bias,
            -1.0,
            1.0,
        );
        let (left_upper, left_lower) = self.lid_controls(left_blink, left_follow);
        let (right_upper, right_lower) = self.lid_controls(right_blink, right_follow);
        let convergence = clamp((right_x - left_x) / self.config.max_vergence, 0.0, 1.0);

        let controls = EyeControls {
            time_seconds: timestamp,
            left_gaze_x: left_x,
            left_gaze_y: left_y,
            right_gaze_x: right_x,
            right_gaze_y: right_y,
            left_blink,
            right_blink,
            left_lid_follow: left_follow,
            right_lid_follow: right_follow,
            left_upper_lid: left_upper,
            right_upper_lid: right_upper,
            left_lower_lid: left_lower,
            right_lower_lid: right_lower,
            convergence,
            fixation_id: fixation.fixation_id.clone(),
            fixation_phase: fixation.phase,
            speech_intensity: speech,
            emphasis: emphasis_value,
            active_semantic_tags: semantic.tags,
        };
        self.validate_controls(&controls)?;
        Ok(controls)
    }

    /// Sample a list of absolute timestamps in any order.
    pub fn sample_times(
        &self,
        times: &[f64],
        speech_intensity: f64,
        emphasis: f64,
        explicit_blink_times: &[f64],
    ) -> Result<Vec<EyeControls>, EyeMotionError> {
        let authored = self.normalize_blink_times(explicit_blink_times)?;
        times
            .iter()
            .map(|time| self.sample(*time, speech_intensity, emphasis, &authored))
            .collect()
    }

    /// Sample one evenly spaced frame sequence over a duration.
    pub fn sample_frames(
        &self,
        duration_s: f64,
        fps: f64,
        speech_intensity: f64,
        emphasis: f64,
        explicit_blink_times: &[f64],
    ) -> Result<Vec<EyeControls>, EyeMotionError> {
        let duration = range("duration_s", duration_s, EPSILON, f64::INFINITY)?;
        let frame_rate = range("fps", fps, EPSILON, 1000.0)?;
        let frame_count = (duration * frame_rate).ceil() as usize;
        let times: Vec<f64> = (0..frame_count).map(|frame| frame as f64 / frame_rate).collect();
        self.sample_times(&times, speech_intensity, emphasis, explicit_blink_times)
    }

    /// Blink events overlapping `[start_s, end_s]`, sorted by onset then id.
    pub fn blink_events(
        &self,
        start_s: f64,
        end_s: f64,
        explicit_blink_times: &[f64],
    ) -> Result<Vec<BlinkEvent>, EyeMotionError> {
        let start = range("blink range start_s", start_s, 0.0, f64::INFINITY)?;
        let end = range("blink range end_s", end_s, 0.0, f64::INFINITY)?;
        if end < start {
            return Err(EyeMotionError(
                "blink range end_s must not precede start_s".to_string(),
            ));
        }
        let mut events: Vec<BlinkEvent> = Vec::new();
        let interval = self.config.automatic_blink_interval_s;
        let first_slot = (start / interval).floor().max(0.0) as i64 - 1;
        let last_slot = (end / interval).ceil() as i64 + 1;
        for slot in first_slot..=last_slot {
            let event = self.automatic_blink_event(slot);
            if event.end_s() >= start && event.left_start_s.min(event.right_start_s) <= end {
                events.push(event);
            }
        }
        for timestamp in self.normalize_blink_times(explicit_blink_times)? {
            let event = self.authored_blink_event(timestamp);
            if event.end_s() >= start && event.left_start_s.min(event.right_start_s) <= end {
                events.push(event);
            }
        }
        events.sort_by(|a, b| {
            a.left_start_s
                .min(a.right_start_s)
                .total_cmp(&b.left_start_s.min(b.right_start_s))
                .then(a.event_id.cmp(&b.event_id))
        });
        Ok(events)
    }

    fn normalize_blink_times(&self, values: &[f64]) -> Result<Vec<f64>, EyeMotionError> {
        let mut normalized: Vec<f64> = values
            .iter()
            .map(|value| range("explicit blink time", *value, 0.0, f64::INFINITY))
            .collect::<Result<_, _>>()?;
        normalized.sort_by(|a, b| a.total_cmp(b));
        normalized.dedup_by(|a, b| a == b);
        Ok(normalized)
    }

    fn prosody_state(
        &self,
        timestamp: f64,
        speech_intensity: f64,
        emphasis: f64,
    ) -> (f64, f64, f64, f64) {
        let mut speech = speech_intensity;
        let mut emphasis = emphasis;
        let mut phrase_boundary: f64 = 0.0;
        let mut blink_opportunity: f64 = 0.0;
        for cue in &self.prosody_cues {
            if cue.start_s <= timestamp && timestamp < cue.end_s {
                speech = speech.max(cue.speech_intensity);
                emphasis = emphasis.max(cue.emphasis);
                phrase_boundary = phrase_boundary.max(cue.phrase_boundary);
                blink_opportunity = blink_opportunity.max(cue.blink_opportunity);
            }
        }
        (speech, emphasis, phrase_boundary, blink_opportunity)
    }

    fn semantic_state(&self, timestamp: f64) -> SemanticState {
        let active: Vec<&SemanticCue> = self
            .semantic_cues
            .iter()
            .filter(|cue| cue.start_s <= timestamp && timestamp < cue.end_s)
            .collect();
        if active.is_empty() {
            return SemanticState::default();
        }
        fn sum(active: &[&SemanticCue], select: impl Fn(&SemanticCue) -> f64) -> f64 {
            active.iter().map(|cue| select(cue)).sum::<f64>()
        }
        let mut tags: Vec<String> = active.iter().map(|cue| cue.tag.clone()).collect();
        tags.sort();
        SemanticState {
            gaze_bias_x: clamp(sum(&active, |cue| cue.gaze_bias_x), -1.0, 1.0),
            gaze_bias_y: clamp(sum(&active, |cue| cue.gaze_bias_y), -1.0, 1.0),
            left_gaze_bias_x: clamp(sum(&active, |cue| cue.left_gaze_bias_x), -0.25, 0.25),
            left_gaze_bias_y: clamp(sum(&active, |cue| cue.left_gaze_bias_y), -0.25, 0.25),
            right_gaze_bias_x: clamp(sum(&active, |cue| cue.right_gaze_bias_x), -0.25, 0.25),
            right_gaze_bias_y: clamp(sum(&active, |cue| cue.right_gaze_bias_y), -0.25, 0.25),
            lid_bias: clamp(sum(&active, |cue| cue.lid_bias), -0.25, 0.25),
            tags,
        }
    }

    fn procedural_fixation(&self, timestamp: f64) -> Fixation {
        let period = self.config.fixation_period_s;
        let slot = (timestamp / period).floor().max(0.0) as u64;
        let phase = clamp((timestamp - slot as f64 * period) / period, 0.0, 1.0);
        Fixation {
            fixation_id: format!("procedural:{slot:06}"),
            x: eye_signed(self.seed, "fixation-x", HashKey::Numeric(slot as i64)) * self.config.fixation_horizontal_range,
            y: eye_signed(self.seed, "fixation-y", HashKey::Numeric(slot as i64)) * self.config.fixation_vertical_range,
            depth: 0.15 + 0.70 * eye_unit(self.seed, "fixation-depth", HashKey::Numeric(slot as i64)),
            left_bias_x: eye_signed(self.seed, "fixation-left-x", HashKey::Numeric(slot as i64)) * self.config.eye_asymmetry,
            left_bias_y: eye_signed(self.seed, "fixation-left-y", HashKey::Numeric(slot as i64)) * self.config.eye_asymmetry,
            right_bias_x: eye_signed(self.seed, "fixation-right-x", HashKey::Numeric(slot as i64)) * self.config.eye_asymmetry,
            right_bias_y: eye_signed(self.seed, "fixation-right-y", HashKey::Numeric(slot as i64)) * self.config.eye_asymmetry,
            phase,
            explicit: false,
        }
    }

    fn raw_fixation(&self, timestamp: f64) -> Fixation {
        for cue in &self.fixation_targets {
            if cue.start_s <= timestamp && timestamp < cue.end_s {
                let phase = clamp(
                    (timestamp - cue.start_s) / (cue.end_s - cue.start_s),
                    0.0,
                    1.0,
                );
                return Fixation {
                    fixation_id: cue.fixation_id.clone(),
                    x: cue.x,
                    y: cue.y,
                    depth: cue.depth,
                    left_bias_x: cue.left_bias_x,
                    left_bias_y: cue.left_bias_y,
                    right_bias_x: cue.right_bias_x,
                    right_bias_y: cue.right_bias_y,
                    phase,
                    explicit: true,
                };
            }
        }
        self.procedural_fixation(timestamp)
    }

    fn fixation(&self, timestamp: f64) -> Result<Fixation, EyeMotionError> {
        let current = self.raw_fixation(timestamp);
        let procedural_boundary =
            (timestamp / self.config.fixation_period_s).floor() * self.config.fixation_period_s;
        let mut boundaries = vec![procedural_boundary];
        for cue in &self.fixation_targets {
            if cue.start_s <= timestamp {
                boundaries.push(cue.start_s);
            }
            if cue.end_s <= timestamp {
                boundaries.push(cue.end_s);
            }
        }
        let boundary = boundaries
            .iter()
            .cloned()
            .max_by(|a, b| a.partial_cmp(b).expect("finite boundaries"))
            .expect("at least one boundary");
        let elapsed = timestamp - boundary;
        let transition = self.config.fixation_transition_s;
        if elapsed >= transition {
            return Ok(current);
        }
        let previous = if boundary <= EPSILON {
            Fixation {
                fixation_id: "neutral".to_string(),
                x: 0.0,
                y: 0.0,
                depth: current.depth,
                left_bias_x: 0.0,
                left_bias_y: 0.0,
                right_bias_x: 0.0,
                right_bias_y: 0.0,
                phase: 0.0,
                explicit: false,
            }
        } else {
            self.raw_fixation((boundary - 1.0e-7).max(0.0))
        };
        if previous.fixation_id == current.fixation_id {
            return Ok(current);
        }
        let amount = smootherstep(elapsed / transition);
        Ok(Fixation {
            fixation_id: current.fixation_id,
            x: mix(previous.x, current.x, amount),
            y: mix(previous.y, current.y, amount),
            depth: mix(previous.depth, current.depth, amount),
            left_bias_x: mix(previous.left_bias_x, current.left_bias_x, amount),
            left_bias_y: mix(previous.left_bias_y, current.left_bias_y, amount),
            right_bias_x: mix(previous.right_bias_x, current.right_bias_x, amount),
            right_bias_y: mix(previous.right_bias_y, current.right_bias_y, amount),
            phase: current.phase,
            explicit: current.explicit,
        })
    }

    fn drift(&self, timestamp: f64) -> (f64, f64, (f64, f64), (f64, f64)) {
        let period = self.config.drift_period_s;
        let phase_x = eye_unit(self.seed, "drift-phase-x", HashKey::Numeric(0)) * std::f64::consts::TAU;
        let phase_y = eye_unit(self.seed, "drift-phase-y", HashKey::Numeric(0)) * std::f64::consts::TAU;
        let amplitude = self.config.drift_amplitude;
        let common_x = amplitude
            * (0.68 * (std::f64::consts::TAU * timestamp / period + phase_x).sin()
                + 0.32 * (std::f64::consts::TAU * timestamp / (period * 1.73) + phase_y).sin());
        let common_y = amplitude
            * 0.72
            * (0.62 * (std::f64::consts::TAU * timestamp / (period * 1.29) + phase_y).sin()
                + 0.38 * (std::f64::consts::TAU * timestamp / (period * 2.11) + phase_x).sin());
        let independent = self.config.eye_asymmetry * 0.40;
        let left = (
            independent * (std::f64::consts::TAU * timestamp / (period * 0.91) + phase_x).sin(),
            independent * (std::f64::consts::TAU * timestamp / (period * 1.17) + phase_y).sin(),
        );
        let right = (
            independent * (std::f64::consts::TAU * timestamp / (period * 1.07) + phase_y).sin(),
            independent * (std::f64::consts::TAU * timestamp / (period * 0.97) + phase_x).sin(),
        );
        (common_x, common_y, left, right)
    }

    fn micro_saccade(&self, timestamp: f64) -> (f64, f64, f64, f64) {
        let interval = self.config.micro_saccade_interval_s;
        let slot = (timestamp / interval).floor() as i64;
        let mut output = [0.0_f64; 4];
        for candidate in [slot - 1, slot] {
            if candidate < 0 {
                continue;
            }
            let start = candidate as f64 * interval
                + (0.18 + 0.50 * eye_unit(self.seed, "micro-time", HashKey::Numeric(candidate))) * interval;
            let duration = self.config.micro_saccade_duration_s
                * (0.82 + 0.36 * eye_unit(self.seed, "micro-duration", HashKey::Numeric(candidate)));
            let elapsed = timestamp - start;
            if !(0.0..duration).contains(&elapsed) {
                continue;
            }
            let attack = duration * 0.18;
            let hold_end = duration * 0.53;
            let envelope = if elapsed < attack {
                smootherstep(elapsed / attack)
            } else if elapsed < hold_end {
                1.0
            } else {
                1.0 - smootherstep((elapsed - hold_end) / (duration - hold_end))
            };
            let amplitude = self.config.micro_saccade_amplitude;
            let common_x = eye_signed(self.seed, "micro-x", HashKey::Numeric(candidate)) * amplitude;
            let common_y = eye_signed(self.seed, "micro-y", HashKey::Numeric(candidate)) * amplitude * 0.65;
            let asymmetry = self.config.eye_asymmetry * 0.55;
            output[0] += envelope * (common_x + eye_signed(self.seed, "micro-lx", HashKey::Numeric(candidate)) * asymmetry);
            output[1] += envelope * (common_y + eye_signed(self.seed, "micro-ly", HashKey::Numeric(candidate)) * asymmetry);
            output[2] += envelope * (common_x + eye_signed(self.seed, "micro-rx", HashKey::Numeric(candidate)) * asymmetry);
            output[3] += envelope * (common_y + eye_signed(self.seed, "micro-ry", HashKey::Numeric(candidate)) * asymmetry);
        }
        (output[0], output[1], output[2], output[3])
    }

    fn automatic_blink_event(&self, slot: i64) -> BlinkEvent {
        let interval = self.config.automatic_blink_interval_s;
        let base = slot as f64 * interval
            + (0.24 + 0.50 * eye_unit(self.seed, "blink-time", HashKey::Numeric(slot as i64))) * interval;
        self.make_blink_event(base, format!("automatic:{slot:06}"), HashKey::Numeric(slot as i64), false)
    }

    fn authored_blink_event(&self, timestamp: f64) -> BlinkEvent {
        let key = format!("{:016}", python_round(timestamp * 1_000_000.0));
        self.make_blink_event(timestamp, format!("authored:{key}"), key.into(), true)
    }

    fn make_blink_event(
        &self,
        base: f64,
        event_id: String,
        key: HashKey,
        authored: bool,
    ) -> BlinkEvent {
        let config = &self.config;
        let close_s = mix(
            config.blink_close_min_s,
            config.blink_close_max_s,
            eye_unit(self.seed, "blink-close", key.clone()),
        );
        let hold_s = mix(
            config.blink_hold_min_s,
            config.blink_hold_max_s,
            eye_unit(self.seed, "blink-hold", key.clone()),
        );
        let open_s = mix(
            config.blink_open_min_s,
            config.blink_open_max_s,
            eye_unit(self.seed, "blink-open", key.clone()),
        );
        let offset = config.blink_asymmetry_max_s * eye_unit(self.seed, "blink-offset", key.clone());
        let (left_start_s, right_start_s) =
            if eye_unit(self.seed, "blink-leading-eye", key.clone()) < 0.5 {
                (base, base + offset)
            } else {
                (base + offset, base)
            };
        let partial = !authored
            && eye_unit(self.seed, "blink-partial", key.clone()) < config.partial_blink_probability;
        let depth = if partial {
            mix(
                config.partial_blink_depth_min,
                config.partial_blink_depth_max,
                eye_unit(self.seed, "blink-depth", key.clone()),
            )
        } else {
            mix(
                config.full_blink_depth_min,
                config.full_blink_depth_max,
                eye_unit(self.seed, "blink-depth", key.clone()),
            )
        };
        let asymmetry =
            eye_signed(self.seed, "blink-depth-asymmetry", key.clone()) * config.blink_depth_asymmetry;
        let mut left_depth = clamp(depth + asymmetry, 0.0, 1.0);
        let mut right_depth = clamp(depth - asymmetry, 0.0, 1.0);
        if partial {
            left_depth = left_depth.min(config.partial_blink_depth_max);
            right_depth = right_depth.min(config.partial_blink_depth_max);
        } else if authored {
            // Authored closures are explicit performance events and must make
            // true contact. Eye timing remains offset, so the result does not
            // become a mechanically simultaneous blink.
            left_depth = 1.0;
            right_depth = 1.0;
        }
        BlinkEvent {
            event_id,
            left_start_s,
            right_start_s,
            close_s,
            hold_s,
            open_s,
            left_depth,
            right_depth,
            partial,
            authored,
        }
    }

    fn blink_curve(timestamp: f64, start: f64, event: &BlinkEvent, depth: f64) -> f64 {
        let mut elapsed = timestamp - start;
        if elapsed < 0.0 {
            return 0.0;
        }
        if elapsed < event.close_s {
            return depth * smootherstep(elapsed / event.close_s);
        }
        elapsed -= event.close_s;
        if elapsed < event.hold_s {
            return depth;
        }
        elapsed -= event.hold_s;
        if elapsed < event.open_s {
            return depth * (1.0 - smootherstep(elapsed / event.open_s));
        }
        0.0
    }

    fn blink_values(&self, timestamp: f64, events: &[BlinkEvent]) -> (f64, f64) {
        let mut left: f64 = 0.0;
        let mut right: f64 = 0.0;
        for event in events {
            left = left.max(Self::blink_curve(timestamp, event.left_start_s, event, event.left_depth));
            right = right.max(Self::blink_curve(timestamp, event.right_start_s, event, event.right_depth));
        }
        (clamp(left, 0.0, 1.0), clamp(right, 0.0, 1.0))
    }

    fn event_active(timestamp: f64, event: &BlinkEvent) -> bool {
        event.left_start_s.min(event.right_start_s) <= timestamp && timestamp <= event.end_s()
    }

    /// Clip both eyes to safe ellipses while retaining safe convergence.
    fn constrain_gaze_pair(
        &self,
        left_x: f64,
        left_y: f64,
        right_x: f64,
        right_y: f64,
    ) -> (f64, f64, f64, f64) {
        let vertical = self.config.gaze_vertical_limit * self.config.iris_safe_margin;
        let horizontal = self.config.gaze_horizontal_limit * self.config.iris_safe_margin;
        let left_y = clamp(left_y, -vertical, vertical);
        let right_y = clamp(right_y, -vertical, vertical);
        let left_allowance = horizontal * (1.0 - (left_y / vertical).powi(2)).max(0.0).sqrt();
        let right_allowance = horizontal * (1.0 - (right_y / vertical).powi(2)).max(0.0).sqrt();

        let desired_disparity = clamp(right_x - left_x, 0.0, self.config.max_vergence);
        let mut disparity = desired_disparity.min(left_allowance + right_allowance);
        let mean = 0.5 * (left_x + right_x);
        let mut lower = (-left_allowance + disparity * 0.5).max(-right_allowance - disparity * 0.5);
        let mut upper = (left_allowance + disparity * 0.5).min(right_allowance - disparity * 0.5);
        if lower > upper {
            disparity = 0.0;
            lower = left_allowance.min(right_allowance) * -1.0;
            upper = left_allowance.min(right_allowance);
        }
        let mean = clamp(mean, lower, upper);
        let left_x = mean - disparity * 0.5;
        let right_x = mean + disparity * 0.5;
        (left_x, left_y, right_x, right_y)
    }

    fn lid_controls(&self, blink: f64, follow: f64) -> (f64, f64) {
        let open_amount = 1.0 - blink;
        let upper = blink + open_amount * clamp(self.config.neutral_upper_lid - 0.20 * follow, 0.0, 1.0);
        let lower = 0.88 * blink + open_amount * clamp(self.config.neutral_lower_lid + 0.07 * follow, 0.0, 1.0);
        (clamp(upper, 0.0, 1.0), clamp(lower, 0.0, 1.0))
    }

    fn validate_controls(&self, controls: &EyeControls) -> Result<(), EyeMotionError> {
        for (name, value) in [
            ("time_seconds", controls.time_seconds),
            ("left_gaze_x", controls.left_gaze_x),
            ("left_gaze_y", controls.left_gaze_y),
            ("right_gaze_x", controls.right_gaze_x),
            ("right_gaze_y", controls.right_gaze_y),
            ("left_blink", controls.left_blink),
            ("right_blink", controls.right_blink),
            ("left_lid_follow", controls.left_lid_follow),
            ("right_lid_follow", controls.right_lid_follow),
            ("left_upper_lid", controls.left_upper_lid),
            ("right_upper_lid", controls.right_upper_lid),
            ("left_lower_lid", controls.left_lower_lid),
            ("right_lower_lid", controls.right_lower_lid),
            ("convergence", controls.convergence),
            ("fixation_phase", controls.fixation_phase),
            ("speech_intensity", controls.speech_intensity),
            ("emphasis", controls.emphasis),
        ] {
            if !value.is_finite() {
                return Err(EyeMotionError(format!("generated non-finite control: {name}")));
            }
        }
        for (name, value) in [
            ("left_gaze_x", controls.left_gaze_x),
            ("left_gaze_y", controls.left_gaze_y),
            ("right_gaze_x", controls.right_gaze_x),
            ("right_gaze_y", controls.right_gaze_y),
            ("left_lid_follow", controls.left_lid_follow),
            ("right_lid_follow", controls.right_lid_follow),
        ] {
            if !(-1.0..=1.0).contains(&value) {
                return Err(EyeMotionError(format!(
                    "generated out-of-range signed control: {name}"
                )));
            }
        }
        for (name, value) in [
            ("left_blink", controls.left_blink),
            ("right_blink", controls.right_blink),
            ("left_upper_lid", controls.left_upper_lid),
            ("right_upper_lid", controls.right_upper_lid),
            ("left_lower_lid", controls.left_lower_lid),
            ("right_lower_lid", controls.right_lower_lid),
            ("convergence", controls.convergence),
            ("fixation_phase", controls.fixation_phase),
            ("speech_intensity", controls.speech_intensity),
            ("emphasis", controls.emphasis),
        ] {
            if !(0.0..=1.0).contains(&value) {
                return Err(EyeMotionError(format!(
                    "generated out-of-range unit control: {name}"
                )));
            }
        }
        let disparity = controls.right_gaze_x - controls.left_gaze_x;
        if disparity < -EPSILON || disparity > self.config.max_vergence + EPSILON {
            return Err(EyeMotionError(
                "generated unsafe divergent or over-converged gaze".to_string(),
            ));
        }
        Ok(())
    }
}

/// `round()` with Python's round-half-to-even tie rule, used for authored
/// blink identifiers. Inputs are validated non-negative timestamps.
pub fn python_round(value: f64) -> i64 {
    let floor = value.floor();
    let fraction = value - floor;
    if fraction > 0.5 {
        return floor as i64 + 1;
    }
    if fraction < 0.5 {
        return floor as i64;
    }
    // Exactly one half: round toward the even neighbor.
    if (floor as i64) % 2 == 0 {
        floor as i64
    } else {
        floor as i64 + 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engine() -> EyeMotionEngine {
        EyeMotionEngine::new(EyeMotionConfig::default(), 1729, vec![], vec![], vec![])
            .expect("default configuration is valid")
    }

    #[test]
    fn sampling_is_absolute_time_and_call_order_independent() {
        let engine = engine();
        let forward = engine.sample(0.4, 0.6, 0.2, &[]).unwrap();
        let reverse = engine.sample_times(&[0.4, 0.2, 0.4], 0.6, 0.2, &[]).unwrap();
        assert_eq!(forward, reverse[0]);
        assert_eq!(reverse[0], reverse[2]);
    }

    #[test]
    fn controls_stay_bounded_and_safe() {
        let engine = engine();
        for index in 0..200 {
            let controls = engine.sample(index as f64 * 0.031, 0.5, 0.1, &[]).unwrap();
            assert!(controls.right_gaze_x - controls.left_gaze_x >= 0.0);
            assert!(controls.left_blink >= 0.0 && controls.left_blink <= 1.0);
        }
    }

    #[test]
    fn authored_blinks_reach_full_closure() {
        let engine = engine();
        let event = engine.authored_blink_event(0.5);
        assert!(event.authored);
        assert_eq!(event.left_depth, 1.0);
        assert_eq!(event.right_depth, 1.0);
    }

    #[test]
    fn fixation_targets_must_not_overlap() {
        let targets = vec![
            FixationTarget {
                fixation_id: "one".into(),
                start_s: 0.0,
                end_s: 1.0,
                x: 0.1,
                y: 0.0,
                ..Default::default()
            },
            FixationTarget {
                fixation_id: "two".into(),
                start_s: 0.9,
                end_s: 2.0,
                x: -0.1,
                y: 0.0,
                ..Default::default()
            },
        ];
        let error = EyeMotionEngine::new(EyeMotionConfig::default(), 1729, targets, vec![], vec![])
            .expect_err("overlapping targets must be rejected");
        assert_eq!(error.0, "explicit fixation targets must not overlap");
    }
}
