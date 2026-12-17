//! Character-agnostic facial animation synthesis on the audio clock.
//!
//! The engine converts a validated speech-control timeline into
//! backend-neutral per-frame rig controls. It owns timing, coarticulation,
//! eye performance, and restrained head motion; render backends own pixels or
//! geometry. Evaluation is absolute-time and seed deterministic so offline
//! Blender, a live GPU runtime, and validation tools can request the same
//! frame in any order.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

use crate::canonical;
use crate::character::CharacterPackage;
use crate::eyes::{EyeControls, EyeMotionConfig, EyeMotionEngine};
use crate::hash::engine_phase;

/// Version marker written into exported control documents.
pub const ENGINE_VERSION: &str = "smooth-character-engine-v2";

pub const SUPPORTED_VISEMES: [&str; 8] = [
    "closed",
    "small",
    "round_o",
    "round_u",
    "rest",
    "teeth",
    "medium",
    "wide",
];

/// Errors raised when input timing or generated controls violate the contract.
#[derive(Debug)]
pub struct AnimationEngineError(pub String);

impl std::fmt::Display for AnimationEngineError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

impl std::error::Error for AnimationEngineError {}

pub type Result<T> = std::result::Result<T, AnimationEngineError>;

fn invalid<T>(message: impl Into<String>) -> Result<T> {
    Err(AnimationEngineError(message.into()))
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

/// Hash semantic timeline content without trusting its declared hash.
pub fn canonical_timeline_sha256(payload: &Value) -> String {
    canonical::canonical_sha256_without_key(payload, "control_timeline_sha256")
}

/// Load and parse a control timeline JSON document.
pub fn load_timeline(path: &std::path::Path) -> Result<Value> {
    let text = std::fs::read_to_string(path).map_err(|error| {
        AnimationEngineError(format!("cannot read control timeline: {error}"))
    })?;
    let payload: Value = serde_json::from_str(&text).map_err(|error| {
        AnimationEngineError(format!("cannot read control timeline: {error}"))
    })?;
    if !payload.is_object() {
        return invalid("control timeline must contain a JSON object");
    }
    Ok(payload)
}

/// One speech event on the presentation timeline.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpeechEvent {
    pub time_seconds: f64,
    pub viseme: &'static str,
    pub intensity: f64,
    pub jaw_hint: f64,
}

/// Eight normalized mouth rig controls.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MouthControls {
    pub jaw_open: f64,
    pub lip_close: f64,
    pub lip_round: f64,
    pub lip_wide: f64,
    pub upper_lip_raise: f64,
    pub lower_lip_depress: f64,
    pub teeth_show: f64,
    pub tongue_show: f64,
}

pub const MOUTH_CONTROL_NAMES: [&str; 8] = [
    "jaw_open",
    "lip_close",
    "lip_round",
    "lip_wide",
    "upper_lip_raise",
    "lower_lip_depress",
    "teeth_show",
    "tongue_show",
];

impl MouthControls {
    pub fn fields(&self) -> [(&'static str, f64); 8] {
        [
            ("jaw_open", self.jaw_open),
            ("lip_close", self.lip_close),
            ("lip_round", self.lip_round),
            ("lip_wide", self.lip_wide),
            ("upper_lip_raise", self.upper_lip_raise),
            ("lower_lip_depress", self.lower_lip_depress),
            ("teeth_show", self.teeth_show),
            ("tongue_show", self.tongue_show),
        ]
    }

    fn get(&self, name: &str) -> f64 {
        self.fields()
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| *value)
            .expect("validated control name")
    }

    fn set(name: &str, value: f64) -> (String, serde_json::Number) {
        let number = serde_json::Number::from_f64(value)
            .expect("mouth controls are finite after clamping");
        (name.to_string(), number)
    }
}

/// Validated character-specific mouth targets and timing.
#[derive(Debug, Clone)]
pub struct MouthMotionConfig {
    pub visual_lead_seconds: f64,
    pub attack_seconds: f64,
    pub release_seconds: f64,
    pub intensity_floor: f64,
    pub jaw_hint_weight: f64,
    pub closure_activation_mix: f64,
    pub closure_minimum_lip_close: f64,
    pub closure_maximum_jaw_open: f64,
    targets: BTreeMap<&'static str, MouthControls>,
}

impl MouthMotionConfig {
    pub fn target(&self, viseme: &str) -> &MouthControls {
        self.targets
            .get(viseme)
            .expect("targets are validated for every supported viseme")
    }
}

/// Four normalized secondary head-motion controls.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct HeadControls {
    pub yaw: f64,
    pub pitch: f64,
    pub roll: f64,
    pub settle: f64,
}

impl HeadControls {
    pub fn fields(&self) -> [(&'static str, f64); 4] {
        [
            ("yaw", self.yaw),
            ("pitch", self.pitch),
            ("roll", self.roll),
            ("settle", self.settle),
        ]
    }
}

/// Validated character-specific secondary head motion.
#[derive(Debug, Clone, Copy)]
pub struct HeadMotionConfig {
    pub motion_scale: f64,
    pub yaw_amplitude: f64,
    pub pitch_amplitude: f64,
    pub roll_amplitude: f64,
    pub silent_motion_scale: f64,
}

/// One complete per-frame control sample.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimationFrame {
    pub frame_index: u32,
    pub time_seconds: f64,
    pub primary_viseme: &'static str,
    pub secondary_viseme: &'static str,
    pub viseme_mix: f64,
    pub speech_intensity: f64,
    pub mouth: MouthControls,
    pub eyes: EyeControls,
    pub head: HeadControls,
}

impl AnimationFrame {
    /// JSON object shape identical to the reference contract.
    pub fn to_value(&self) -> Value {
        let mouth: serde_json::Map<String, Value> = self
            .mouth
            .fields()
            .iter()
            .map(|(name, value)| (name.to_string(), Value::Number(MouthControls::set(name, *value).1)))
            .collect();
        let head: serde_json::Map<String, Value> = self
            .head
            .fields()
            .iter()
            .map(|(name, value)| (name.to_string(), Value::Number(MouthControls::set(name, *value).1)))
            .collect();
        let eyes: Value = serde_json::to_value(&self.eyes).expect("eye controls serialize");
        let mut object = serde_json::Map::new();
        object.insert("frame_index".into(), self.frame_index.into());
        object.insert("time_seconds".into(), self.time_seconds.into());
        object.insert("primary_viseme".into(), self.primary_viseme.into());
        object.insert("secondary_viseme".into(), self.secondary_viseme.into());
        object.insert("viseme_mix".into(), self.viseme_mix.into());
        object.insert("speech_intensity".into(), self.speech_intensity.into());
        object.insert("mouth".into(), Value::Object(mouth));
        object.insert("eyes".into(), eyes);
        object.insert("head".into(), Value::Object(head));
        Value::Object(object)
    }
}

fn config_number(
    values: &serde_json::Map<String, Value>,
    key: &str,
    label: &str,
    minimum: f64,
    maximum: f64,
) -> Result<f64> {
    let raw = values.get(key).ok_or_else(|| {
        AnimationEngineError(format!("{label}.{key} must be a JSON number"))
    })?;
    let value = raw.as_f64().ok_or_else(|| {
        AnimationEngineError(format!("{label}.{key} must be a JSON number"))
    })?;
    if !value.is_finite() {
        return invalid(format!("{label}.{key} must be finite"));
    }
    if value < minimum || value > maximum {
        return invalid(format!("{label}.{key} must be in [{minimum}, {maximum}]"));
    }
    Ok(value)
}

fn metadata_object<'a>(
    parent: &'a Value,
    key: &str,
    label: &str,
) -> Result<&'a serde_json::Map<String, Value>> {
    parent
        .get(key)
        .and_then(Value::as_object)
        .ok_or_else(|| AnimationEngineError(format!("{label}.{key} must be an object")))
}

fn metadata_member<'a>(
    parent: &'a serde_json::Map<String, Value>,
    key: &str,
    label: &str,
) -> Result<&'a serde_json::Map<String, Value>> {
    parent
        .get(key)
        .and_then(Value::as_object)
        .ok_or_else(|| AnimationEngineError(format!("{label}.{key} must be an object")))
}

fn rig_control_bounds(
    package: &CharacterPackage,
    names: &[&str],
) -> Result<BTreeMap<String, (f64, f64)>> {
    let rig = package.rig();
    let controls = metadata_object(rig, "controls", "character rig")?;
    let mut bounds = BTreeMap::new();
    for name in names {
        let control = metadata_member(controls, name, "character rig.controls")?;
        let minimum = config_number(
            control,
            "minimum",
            &format!("character rig.controls.{name}"),
            -1.0,
            1.0,
        )?;
        let maximum = config_number(
            control,
            "maximum",
            &format!("character rig.controls.{name}"),
            -1.0,
            1.0,
        )?;
        let rest = config_number(
            control,
            "rest",
            &format!("character rig.controls.{name}"),
            -1.0,
            1.0,
        )?;
        if minimum > maximum || rest < minimum || rest > maximum {
            return invalid(format!(
                "character rig.controls.{name} has invalid bounds or rest value"
            ));
        }
        bounds.insert(name.to_string(), (minimum, maximum));
    }
    Ok(bounds)
}

/// Load and validate the character-owned mouth performance profile.
pub fn mouth_config_from_character(package: &CharacterPackage) -> Result<MouthMotionConfig> {
    let animation = package.animation();
    let timing = metadata_object(animation, "timing", "character animation")?;
    let raw = metadata_object(animation, "mouth_motion", "character animation")?;
    let closure = metadata_member(raw, "categorical_bilabial_closure", "mouth_motion")?;
    let raw_targets = metadata_member(raw, "targets", "mouth_motion")?;
    if raw_targets.len() != SUPPORTED_VISEMES.len()
        || !SUPPORTED_VISEMES.iter().all(|viseme| raw_targets.contains_key(*viseme))
    {
        return invalid(
            "mouth_motion.targets must define exactly the supported viseme set",
        );
    }
    let rig_bounds = rig_control_bounds(package, &MOUTH_CONTROL_NAMES)?;

    let mut targets = BTreeMap::new();
    for viseme in SUPPORTED_VISEMES {
        let target = raw_targets
            .get(viseme)
            .and_then(Value::as_object)
            .filter(|target| {
                target.len() == MOUTH_CONTROL_NAMES.len()
                    && MOUTH_CONTROL_NAMES.iter().all(|name| target.contains_key(*name))
            })
            .ok_or_else(|| {
                AnimationEngineError(format!(
                    "mouth_motion.targets.{viseme} must define exactly the mouth controls"
                ))
            })?;
        let mut controls = Vec::with_capacity(MOUTH_CONTROL_NAMES.len());
        for name in MOUTH_CONTROL_NAMES {
            let value = config_number(
                target,
                name,
                &format!("mouth_motion.targets.{viseme}"),
                0.0,
                1.0,
            )?;
            let (minimum, maximum) = rig_bounds[name];
            if value < minimum || value > maximum {
                return invalid(format!(
                    "mouth_motion.targets.{viseme}.{name} exceeds its rig bounds"
                ));
            }
            controls.push(value);
        }
        let [jaw_open, lip_close, lip_round, lip_wide, upper_lip_raise, lower_lip_depress, teeth_show, tongue_show] =
            controls.try_into().expect("eight controls");
        targets.insert(
            viseme,
            MouthControls {
                jaw_open,
                lip_close,
                lip_round,
                lip_wide,
                upper_lip_raise,
                lower_lip_depress,
                teeth_show,
                tongue_show,
            },
        );
    }

    let closure_target = targets["closed"];
    if closure_target.lip_close < 0.95 || closure_target.jaw_open > 0.05 {
        return invalid(
            "mouth_motion closed target must preserve categorical bilabial closure",
        );
    }
    let closure_minimum = config_number(
        closure,
        "minimum_lip_close",
        "mouth_motion.categorical_bilabial_closure",
        0.95,
        1.0,
    )?;
    let closure_maximum = config_number(
        closure,
        "maximum_jaw_open",
        "mouth_motion.categorical_bilabial_closure",
        0.0,
        0.05,
    )?;
    Ok(MouthMotionConfig {
        visual_lead_seconds: config_number(timing, "visual_lead_ms", "character animation.timing", 0.0, 250.0)? / 1000.0,
        attack_seconds: config_number(timing, "mouth_attack_ms", "character animation.timing", 1.0, 500.0)? / 1000.0,
        release_seconds: config_number(timing, "mouth_release_ms", "character animation.timing", 1.0, 750.0)? / 1000.0,
        intensity_floor: config_number(raw, "intensity_floor", "mouth_motion", 0.0, 1.0)?,
        jaw_hint_weight: config_number(raw, "jaw_hint_weight", "mouth_motion", 0.0, 1.0)?,
        closure_activation_mix: config_number(
            closure,
            "activation_mix",
            "mouth_motion.categorical_bilabial_closure",
            0.5,
            1.0,
        )?,
        closure_minimum_lip_close: closure_minimum,
        closure_maximum_jaw_open: closure_maximum,
        targets,
    })
}

/// Load and validate restrained character-owned head amplitudes.
pub fn head_config_from_character(package: &CharacterPackage) -> Result<HeadMotionConfig> {
    let animation = package.animation();
    let raw = metadata_object(animation, "secondary_motion", "character animation")?;
    let rig_bounds = rig_control_bounds(
        package,
        &["head_yaw", "head_pitch", "head_roll", "head_settle"],
    )?;
    let config = HeadMotionConfig {
        motion_scale: config_number(raw, "head_motion_scale", "secondary_motion", 0.0, 2.0)?,
        yaw_amplitude: config_number(raw, "head_yaw_amplitude", "secondary_motion", 0.0, 1.0)?,
        pitch_amplitude: config_number(raw, "head_pitch_amplitude", "secondary_motion", 0.0, 1.0)?,
        roll_amplitude: config_number(raw, "head_roll_amplitude", "secondary_motion", 0.0, 1.0)?,
        silent_motion_scale: config_number(raw, "silent_motion_scale", "secondary_motion", 0.0, 1.0)?,
    };
    for (axis, amplitude) in [
        ("head_yaw", config.yaw_amplitude),
        ("head_pitch", config.pitch_amplitude),
        ("head_roll", config.roll_amplitude),
    ] {
        let (minimum, maximum) = rig_bounds[axis];
        let available = minimum.abs().min(maximum.abs());
        if config.motion_scale * amplitude > available {
            return invalid(format!(
                "secondary_motion {axis} amplitude exceeds its rig bounds"
            ));
        }
    }
    let (settle_minimum, settle_maximum) = rig_bounds["head_settle"];
    if settle_minimum > 0.0 || settle_maximum < 1.0 {
        return invalid(
            "character rig.controls.head_settle must contain normalized [0, 1] output",
        );
    }
    Ok(config)
}

fn scaled_target(event: &SpeechEvent, config: &MouthMotionConfig) -> MouthControls {
    let target = *config.target(event.viseme);
    if event.viseme == "closed" {
        return target;
    }
    let rest = *config.target("rest");
    let amount = config.intensity_floor + (1.0 - config.intensity_floor) * event.intensity;
    let mut values: Vec<f64> = target
        .fields()
        .iter()
        .map(|(name, value)| mix(rest.get(name), *value, amount))
        .collect();
    values[0] = clamp(
        (1.0 - config.jaw_hint_weight) * values[0] + config.jaw_hint_weight * event.jaw_hint,
        0.0,
        1.0,
    );
    let [jaw_open, lip_close, lip_round, lip_wide, upper_lip_raise, lower_lip_depress, teeth_show, tongue_show] =
        values.try_into().expect("eight controls");
    MouthControls {
        jaw_open,
        lip_close,
        lip_round,
        lip_wide,
        upper_lip_raise,
        lower_lip_depress,
        teeth_show,
        tongue_show,
    }
}

fn mix_mouth(first: MouthControls, second: MouthControls, amount: f64) -> MouthControls {
    let values: Vec<f64> = first
        .fields()
        .iter()
        .zip(second.fields())
        .map(|((_, a), (_, b))| clamp(mix(*a, b, amount), 0.0, 1.0))
        .collect();
    let [jaw_open, lip_close, lip_round, lip_wide, upper_lip_raise, lower_lip_depress, teeth_show, tongue_show] =
        values.try_into().expect("eight controls");
    MouthControls {
        jaw_open,
        lip_close,
        lip_round,
        lip_wide,
        upper_lip_raise,
        lower_lip_depress,
        teeth_show,
        tongue_show,
    }
}

/// Map character tuning metadata onto the backend-neutral eye engine.
pub fn eye_config_from_character(package: &CharacterPackage) -> Result<EyeMotionConfig> {
    let animation = package.animation();
    let raw = animation
        .get("eye_motion")
        .cloned()
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
    if !raw.is_object() {
        return invalid("character eye_motion metadata must be an object");
    }
    serde_json::from_value(raw).map_err(|error| {
        AnimationEngineError(format!("invalid character eye_motion metadata: {error}"))
    })
}

/// Generate smooth facial controls for one validated character package.
#[derive(Debug, Clone)]
pub struct AnimationEngine {
    package: CharacterPackage,
    timeline: Value,
    duration: f64,
    semantic_timeline_sha256: String,
    seed: u64,
    events: Vec<SpeechEvent>,
    event_times: Vec<f64>,
    blink_times: Vec<f64>,
    mouth_config: MouthMotionConfig,
    head_config: HeadMotionConfig,
    eye_engine: EyeMotionEngine,
}

impl AnimationEngine {
    /// Build an engine from one validated package and one timeline document.
    ///
    /// `expected_audio_sha256` binds the timeline to one narration; pass the
    /// narration hash when the timeline must not be reused elsewhere.
    pub fn new(
        package: CharacterPackage,
        timeline: Value,
        seed: Option<u64>,
        expected_audio_sha256: Option<&str>,
    ) -> Result<Self> {
        let duration = timeline
            .get("duration")
            .and_then(Value::as_f64)
            .ok_or_else(|| AnimationEngineError("timeline.duration must be finite".to_string()))?;
        if !duration.is_finite() {
            return invalid("timeline.duration must be finite");
        }
        if duration <= 0.0 {
            return invalid("timeline.duration must be positive");
        }
        let declared_hash = timeline.get("control_timeline_sha256").cloned();
        let semantic_timeline_sha256 = canonical_timeline_sha256(&timeline);
        if let Some(declared_hash) = declared_hash {
            if declared_hash.as_str() != Some(semantic_timeline_sha256.as_str()) {
                return invalid("timeline semantic hash does not match its payload");
            }
        }
        let audio_hash = timeline.get("audio_sha256").and_then(Value::as_str);
        if let Some(expected_audio_sha256) = expected_audio_sha256 {
            if audio_hash != Some(expected_audio_sha256) {
                return invalid(
                    "timeline audio binding does not match the selected narration",
                );
            }
        }
        let raw_seed = match seed {
            Some(seed) => seed,
            None => match timeline.get("seed") {
                None | Some(Value::Null) => 1729,
                Some(value) => {
                    let value = value.as_u64().ok_or_else(|| {
                        AnimationEngineError("seed must be an integer in [0, 2^63)".to_string())
                    })?;
                    if value >= 1 << 63 {
                        return invalid("seed must be an integer in [0, 2^63)");
                    }
                    value
                }
            },
        };
        let seed = raw_seed;
        let events = load_events(timeline.get("events"))?;
        let event_times = events.iter().map(|event| event.time_seconds).collect();
        let blink_times = load_blink_times(timeline.get("blink_times"), duration)?;
        let mouth_config = mouth_config_from_character(&package)?;
        let head_config = head_config_from_character(&package)?;
        let eye_config = eye_config_from_character(&package)?;
        let eye_engine =
            EyeMotionEngine::new(eye_config, seed, vec![], vec![], vec![])
                .map_err(|error| AnimationEngineError(error.0))?;
        Ok(Self {
            package,
            timeline,
            duration,
            semantic_timeline_sha256,
            seed,
            events,
            event_times,
            blink_times,
            mouth_config,
            head_config,
            eye_engine,
        })
    }

    pub fn package(&self) -> &CharacterPackage {
        &self.package
    }

    pub fn timeline(&self) -> &Value {
        &self.timeline
    }

    pub fn duration(&self) -> f64 {
        self.duration
    }

    pub fn semantic_timeline_sha256(&self) -> &str {
        &self.semantic_timeline_sha256
    }

    pub fn seed(&self) -> u64 {
        self.seed
    }

    fn event_pair(&self, timestamp: f64) -> (&SpeechEvent, &SpeechEvent, f64) {
        let right = self
            .event_times
            .partition_point(|time| *time <= timestamp);
        if right == 0 {
            return (&self.events[0], &self.events[0], 0.0);
        }
        if right >= self.events.len() {
            return (
                self.events.last().expect("non-empty events"),
                self.events.last().expect("non-empty events"),
                0.0,
            );
        }
        let first = &self.events[right - 1];
        let second = &self.events[right];
        let span = (second.time_seconds - first.time_seconds).max(1.0e-9);
        (first, second, smootherstep((timestamp - first.time_seconds) / span))
    }

    /// Evaluate character-tuned anticipatory coarticulation on absolute time.
    fn mouth_event_pair(&self, timestamp: f64) -> (&SpeechEvent, &SpeechEvent, f64) {
        let mouth_time = clamp(
            timestamp + self.mouth_config.visual_lead_seconds,
            0.0,
            self.duration,
        );
        let right = self
            .event_times
            .partition_point(|time| *time <= mouth_time);
        if right == 0 {
            return (&self.events[0], &self.events[0], 0.0);
        }
        if right >= self.events.len() {
            return (
                self.events.last().expect("non-empty events"),
                self.events.last().expect("non-empty events"),
                0.0,
            );
        }
        let first = &self.events[right - 1];
        let second = &self.events[right];
        let is_attack = second.viseme == "closed"
            || (second.viseme != "rest" && second.intensity >= first.intensity);
        let window = if is_attack {
            self.mouth_config.attack_seconds
        } else {
            self.mouth_config.release_seconds
        };
        let transition_start = second.time_seconds - window;
        let amount = smootherstep((mouth_time - transition_start) / window);
        (first, second, amount)
    }

    fn head_controls(&self, timestamp: f64, intensity: f64) -> HeadControls {
        let config = self.head_config;
        let activity =
            config.silent_motion_scale + (1.0 - config.silent_motion_scale) * intensity;
        let yaw = activity
            * config.motion_scale
            * config.yaw_amplitude
            * (timestamp * 0.71 + engine_phase(self.seed, "head-yaw")).sin();
        let pitch = activity
            * config.motion_scale
            * config.pitch_amplitude
            * (timestamp * 0.93 + engine_phase(self.seed, "head-pitch")).sin();
        let roll = activity
            * config.motion_scale
            * config.roll_amplitude
            * (timestamp * 0.57 + engine_phase(self.seed, "head-roll")).sin();
        let settle = clamp(
            0.5 + 0.5 * (timestamp * 0.41 + engine_phase(self.seed, "head-settle")).sin(),
            0.0,
            1.0,
        );
        HeadControls {
            yaw,
            pitch,
            roll,
            settle,
        }
    }

    /// Sample one presentation instant; the timestamp must sit on the
    /// timeline. Full closure is categorical and is never averaged away at
    /// its target.
    pub fn sample(&self, timestamp: f64, frame_index: u32) -> Result<AnimationFrame> {
        if !timestamp.is_finite() {
            return invalid("timestamp must be finite");
        }
        if timestamp < 0.0 || timestamp > self.duration + 1.0e-9 {
            return invalid("timestamp is outside the presentation timeline");
        }
        let (speech_first, speech_second, speech_mix) = self.event_pair(timestamp);
        let intensity = mix(speech_first.intensity, speech_second.intensity, speech_mix);
        let (first, second, amount) = self.mouth_event_pair(timestamp);
        let mut mouth = mix_mouth(
            scaled_target(first, &self.mouth_config),
            scaled_target(second, &self.mouth_config),
            amount,
        );
        if second.viseme == "closed" && amount >= self.mouth_config.closure_activation_mix {
            let mut fields: Vec<(&'static str, f64)> = mouth.fields().into();
            for (name, value) in fields.iter_mut() {
                match *name {
                    "lip_close" => {
                        *value = value.max(self.mouth_config.closure_minimum_lip_close)
                    }
                    "jaw_open" => *value = value.min(self.mouth_config.closure_maximum_jaw_open),
                    _ => {}
                }
            }
            mouth = fields_to_mouth(fields);
        }
        let eyes = self
            .eye_engine
            .sample(timestamp, intensity, 0.0, &self.blink_times)
            .map_err(|error| AnimationEngineError(error.0))?;
        Ok(AnimationFrame {
            frame_index,
            time_seconds: timestamp,
            primary_viseme: first.viseme,
            secondary_viseme: second.viseme,
            viseme_mix: amount,
            speech_intensity: intensity,
            mouth,
            eyes,
            head: self.head_controls(timestamp, intensity),
        })
    }

    /// Sample one evenly spaced frame sequence at `fps` frames per second.
    pub fn sample_frames(&self, fps: u32) -> Result<Vec<AnimationFrame>> {
        if fps == 0 || fps > 240 {
            return invalid("fps must be an integer in [1, 240]");
        }
        let frame_count = (self.duration * f64::from(fps)).ceil() as usize;
        (0..frame_count)
            .map(|index| self.sample(index as f64 / f64::from(fps), index as u32))
            .collect()
    }

    /// Hash the canonical form of sampled frames.
    pub fn controls_sha256(frames: &[AnimationFrame]) -> String {
        let payload = Value::Array(frames.iter().map(AnimationFrame::to_value).collect());
        canonical::canonical_sha256(&payload)
    }
}

fn fields_to_mouth(fields: Vec<(&'static str, f64)>) -> MouthControls {
    let [jaw_open, lip_close, lip_round, lip_wide, upper_lip_raise, lower_lip_depress, teeth_show, tongue_show] =
        fields
            .iter()
            .map(|(_, value)| *value)
            .collect::<Vec<f64>>()
            .try_into()
            .expect("eight mouth controls");
    MouthControls {
        jaw_open,
        lip_close,
        lip_round,
        lip_wide,
        upper_lip_raise,
        lower_lip_depress,
        teeth_show,
        tongue_show,
    }
}

fn load_events(raw_events: Option<&Value>) -> Result<Vec<SpeechEvent>> {
    let raw_events = raw_events
        .and_then(Value::as_array)
        .filter(|events| !events.is_empty())
        .ok_or_else(|| {
            AnimationEngineError("timeline.events must be a non-empty array".to_string())
        })?;
    let mut events = Vec::with_capacity(raw_events.len());
    let mut previous = -1.0_f64;
    for (index, raw) in raw_events.iter().enumerate() {
        let object = raw.as_object().ok_or_else(|| {
            AnimationEngineError(format!("timeline event {index} must be an object"))
        })?;
        let time_seconds = object
            .get("time")
            .and_then(Value::as_f64)
            .ok_or_else(|| AnimationEngineError(format!("event {index} time must be finite")))?;
        if !time_seconds.is_finite() {
            return invalid(format!("event {index} time must be finite"));
        }
        if time_seconds < 0.0 || time_seconds < previous {
            return invalid(format!("event {index} has non-monotonic time"));
        }
        let viseme_name = object
            .get("viseme")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                AnimationEngineError(format!("event {index} has unsupported viseme"))
            })?;
        let viseme = SUPPORTED_VISEMES
            .iter()
            .find(|candidate| **candidate == viseme_name)
            .ok_or_else(|| {
                AnimationEngineError(format!(
                    "event {index} has unsupported viseme {viseme_name:?}"
                ))
            })?;
        let intensity = clamp(
            object.get("intensity").and_then(Value::as_f64).unwrap_or(0.0),
            0.0,
            1.0,
        );
        let jaw_hint = clamp(
            object
                .get("jaw_open")
                .and_then(Value::as_f64)
                .unwrap_or(intensity),
            0.0,
            1.0,
        );
        events.push(SpeechEvent {
            time_seconds,
            viseme,
            intensity,
            jaw_hint,
        });
        previous = time_seconds;
    }
    Ok(events)
}

fn load_blink_times(values: Option<&Value>, duration: f64) -> Result<Vec<f64>> {
    let values = values
        .and_then(Value::as_array)
        .ok_or_else(|| AnimationEngineError("timeline.blink_times must be an array".to_string()))?;
    let mut normalized = Vec::with_capacity(values.len());
    for (index, value) in values.iter().enumerate() {
        let timestamp = value.as_f64().ok_or_else(|| {
            AnimationEngineError(format!("blink time {index} must be finite"))
        })?;
        if !timestamp.is_finite() {
            return invalid(format!("blink time {index} must be finite"));
        }
        if timestamp < 0.0 || timestamp > duration {
            return invalid(format!("blink time {index} is outside the timeline"));
        }
        normalized.push(timestamp);
    }
    normalized.sort_by(|a, b| a.partial_cmp(b).expect("validated finite"));
    normalized.dedup_by(|a, b| a == b);
    Ok(normalized)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::character::load_character_package;
    use std::path::Path;

    fn example_package() -> CharacterPackage {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../characters")
            .canonicalize()
            .expect("characters directory exists");
        load_character_package(&root, "example").expect("example package is valid")
    }

    fn fixture_timeline() -> Value {
        let mut payload = serde_json::Map::new();
        payload.insert("schema_version".into(), 1.into());
        payload.insert("audio_sha256".into(), "a".repeat(64).into());
        payload.insert("duration".into(), 1.0.into());
        payload.insert("seed".into(), 1729.into());
        payload.insert("animation_hz".into(), 15.0.into());
        payload.insert("blink_times".into(), serde_json::json!([0.45]));
        payload.insert(
            "events".into(),
            serde_json::json!([
                {"time": 0.0, "viseme": "rest", "intensity": 0.0, "jaw_open": 0.0},
                {"time": 0.25, "viseme": "round_o", "intensity": 0.8, "jaw_open": 0.7},
                {"time": 0.50, "viseme": "closed", "intensity": 0.9, "jaw_open": 0.0},
                {"time": 0.75, "viseme": "wide", "intensity": 0.7, "jaw_open": 0.8},
            ]),
        );
        let value = Value::Object(payload);
        let mut object = value.as_object().expect("object").clone();
        object.insert(
            "control_timeline_sha256".into(),
            canonical_timeline_sha256(&value).into(),
        );
        Value::Object(object)
    }

    fn engine() -> AnimationEngine {
        AnimationEngine::new(
            example_package(),
            fixture_timeline(),
            None,
            Some(&"a".repeat(64)),
        )
        .expect("fixture builds an engine")
    }

    #[test]
    fn deterministic_frames_are_bounded_and_independent() {
        let first = engine();
        let second = engine();
        let first_frames = first.sample_frames(30).expect("frames");
        let second_frames = second.sample_frames(30).expect("frames");
        assert_eq!(first_frames.len(), 30);
        assert_eq!(
            AnimationEngine::controls_sha256(&first_frames),
            AnimationEngine::controls_sha256(&second_frames)
        );
        assert!(first_frames
            .iter()
            .any(|frame| frame.eyes.left_gaze_x != frame.eyes.right_gaze_x));
        assert!(first_frames
            .iter()
            .any(|frame| frame.eyes.left_blink != frame.eyes.right_blink));
        for frame in &first_frames {
            assert!(frame.eyes.right_gaze_x - frame.eyes.left_gaze_x >= 0.0);
            for (_, value) in frame.mouth.fields() {
                assert!((0.0..=1.0).contains(&value));
            }
        }
    }

    #[test]
    fn sampling_is_absolute_time_and_call_order_independent() {
        let target = engine();
        let forward: Vec<AnimationFrame> = [0.1, 0.4, 0.8]
            .iter()
            .map(|time| target.sample(*time, 0).expect("frame"))
            .collect();
        let mut reverse: Vec<AnimationFrame> = [0.8, 0.4, 0.1]
            .iter()
            .map(|time| target.sample(*time, 0).expect("frame"))
            .collect();
        reverse.reverse();
        assert_eq!(forward, reverse);
    }

    #[test]
    fn preserves_categorical_bilabial_closure() {
        let target = engine();
        let frame = target.sample(0.49, 0).expect("frame");
        assert!(frame.mouth.lip_close >= 0.95);
        assert!(frame.mouth.jaw_open <= 0.05);
    }

    #[test]
    fn declared_semantic_hash_is_enforced() {
        let mut timeline = fixture_timeline();
        timeline.as_object_mut().unwrap().insert(
            "control_timeline_sha256".into(),
            "0".repeat(64).into(),
        );
        let error = AnimationEngine::new(example_package(), timeline, None, None)
            .expect_err("mismatched declared hash must fail");
        assert_eq!(error.0, "timeline semantic hash does not match its payload");
    }
}
