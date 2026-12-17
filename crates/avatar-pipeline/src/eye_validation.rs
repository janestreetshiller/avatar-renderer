//! Back-test refined smooth eye controls recorded in a sequence manifest.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{json, Map, Value};

use avatar_core::{character::load_character_package, hash::sha256_file};

pub const GAZE: [&str; 4] = ["left_gaze_x", "left_gaze_y", "right_gaze_x", "right_gaze_y"];
pub const LID_FOLLOW: [&str; 2] = ["left_lid_follow", "right_lid_follow"];
pub const SIGNED_LANES: [&str; 6] = [
    "left_gaze_x",
    "left_gaze_y",
    "right_gaze_x",
    "right_gaze_y",
    "left_lid_follow",
    "right_lid_follow",
];
pub const UNIT_LANES: [&str; 2] = ["left_blink", "right_blink"];
pub const MAX_JUMP: f64 = 0.25;
pub const MAX_P95_SECOND: f64 = 0.12;
pub const MAX_P95_THIRD: f64 = 0.08;
pub const MAX_RENDERED_EYE_JUMP: f64 = 0.08;
pub const MAX_RENDERED_EYE_P95: f64 = 0.04;
pub const MIN_OPEN_PUPIL_DARK_FRACTION: f64 = 0.30;
pub const MAX_CLOSED_PUPIL_DARK_FRACTION: f64 = 0.15;
pub const FULL_CLOSURE_CONTROL: f64 = 0.95;
pub const MAX_BLINK_JUMP: f64 = 0.80;
pub const MAX_BLINK_P95_SECOND: f64 = 0.35;
pub const MAX_BLINK_P95_THIRD: f64 = 0.45;

/// Errors raised when an eye-control manifest is incomplete or malformed.
#[derive(Debug)]
pub enum EyeValidationError {
    Io(std::io::Error),
    Image(image::ImageError),
    Invalid(String),
}

impl std::fmt::Display for EyeValidationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EyeValidationError::Io(error) => write!(formatter, "{error}"),
            EyeValidationError::Image(error) => write!(formatter, "{error}"),
            EyeValidationError::Invalid(message) => write!(formatter, "{message}"),
        }
    }
}

impl std::error::Error for EyeValidationError {}

impl From<std::io::Error> for EyeValidationError {
    fn from(error: std::io::Error) -> Self {
        EyeValidationError::Io(error)
    }
}

impl From<image::ImageError> for EyeValidationError {
    fn from(error: image::ImageError) -> Self {
        EyeValidationError::Image(error)
    }
}

fn invalid<T>(message: impl Into<String>) -> Result<T, EyeValidationError> {
    Err(EyeValidationError::Invalid(message.into()))
}

fn percentile(values: &[f64], fraction: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut ordered: Vec<f64> = values.to_vec();
    ordered.sort_by(|a, b| a.total_cmp(b));
    let position = ((ordered.len() as f64 * fraction).ceil() as usize).saturating_sub(1);
    ordered[position]
}

fn differences(values: &[f64], order: usize) -> Vec<f64> {
    let mut current: Vec<f64> = values.to_vec();
    for _ in 0..order {
        if current.len() < 2 {
            return Vec::new();
        }
        current = current[1..]
            .iter()
            .zip(current.iter())
            .map(|(value, previous)| value - previous)
            .collect();
    }
    current
}

fn check(name: &str, passed: bool, measured: Value, expected: String) -> Value {
    json!({
        "name": name,
        "passed": passed,
        "measured": measured,
        "expected": expected,
    })
}

fn rendered_eye_evidence(
    frames: &[Value],
    frames_root: &Path,
    registration: &Value,
) -> Result<(Vec<Value>, Value), EyeValidationError> {
    let root = frames_root
        .canonicalize()
        .map_err(|error| EyeValidationError::Io(error))?;
    if !root.is_dir() {
        return invalid("Rendered frame root must be a directory");
    }
    let eye_region: Vec<i64> = registration["feature_regions"]["eyes"]["source_box"]
        .as_array()
        .map(|values| values.iter().filter_map(Value::as_i64).collect())
        .unwrap_or_default();
    let left_entry = &registration["feature_regions"]["eyes"]["left_iris"];
    let right_entry = &registration["feature_regions"]["eyes"]["right_iris"];
    let expected_width = registration["portrait"]["width"].as_u64().unwrap_or(0) as u32;
    let expected_height = registration["portrait"]["height"].as_u64().unwrap_or(0) as u32;
    if eye_region.len() != 4 {
        return invalid("Character eye source_box must contain four coordinates");
    }
    if expected_width == 0 || expected_height == 0 {
        return invalid("Character has incomplete rendered-eye registration");
    }

    let mut images: Vec<image::RgbImage> = Vec::with_capacity(frames.len());
    let mut binding_errors = 0u64;
    for (index, frame) in frames.iter().enumerate() {
        let name = frame
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| Path::new(name).file_name().map(|file| file == *name).unwrap_or(false))
            .ok_or_else(|| {
                EyeValidationError::Invalid(format!(
                    "Frame {index} has an unsafe or missing filename"
                ))
            })?;
        let path = root.join(name);
        if path.symlink_metadata().map(|m| m.file_type().is_symlink()).unwrap_or(false) {
            return invalid(format!("Frame {index} must not be a symbolic link"));
        }
        let resolved = path
            .canonicalize()
            .map_err(|error| EyeValidationError::Io(error))?;
        if resolved.parent() != Some(root.as_path()) || !resolved.is_file() {
            return invalid(format!("Frame {index} escapes the rendered frame root"));
        }
        let expected_hash = frame.get("sha256").and_then(Value::as_str);
        let expected_bytes = frame.get("bytes").and_then(Value::as_u64);
        if expected_hash != sha256_file(&resolved).ok().as_deref()
            || expected_bytes != std::fs::metadata(&resolved).ok().map(|m| m.len())
        {
            binding_errors += 1;
        }
        let decoded = image::open(&resolved)?;
        let converted = decoded.to_rgb8();
        if (converted.width(), converted.height()) != (expected_width, expected_height) {
            return invalid(format!(
                "Frame {index} has dimensions {}x{}, expected {expected_width}x{expected_height}",
                converted.width(),
                converted.height()
            ));
        }
        images.push(converted);
    }

    let (left, top, right, bottom) = (
        eye_region[0] as u32,
        eye_region[1] as u32,
        eye_region[2] as u32,
        eye_region[3] as u32,
    );
    let mut temporal_differences: Vec<f64> = Vec::with_capacity(images.len().saturating_sub(1));
    for index in 1..images.len() {
        let mut sum = 0.0_f64;
        let mut count = 0u64;
        for y in top..bottom.min(images[index].height()) {
            for x in left..right.min(images[index].width()) {
                let current = images[index].get_pixel(x, y).0;
                let previous = images[index - 1].get_pixel(x, y).0;
                for channel in 0..3 {
                    sum += (current[channel] as i64 - previous[channel] as i64).unsigned_abs() as f64;
                }
                count += 3;
            }
        }
        temporal_differences.push(sum / count as f64 / 255.0);
    }

    let mut open_dark_fractions: Vec<f64> = Vec::new();
    let mut closed_dark_fractions: Vec<f64> = Vec::new();
    for (frame, image) in frames.iter().zip(images.iter()) {
        let controls = frame
            .get("eye_controls")
            .and_then(Value::as_object)
            .ok_or_else(|| EyeValidationError::Invalid("frame has no eye_controls".to_string()))?;
        for (label, entry) in [("left", left_entry), ("right", right_entry)] {
            let center = entry
                .get("center")
                .and_then(Value::as_array)
                .map(|values| values.iter().filter_map(Value::as_f64).collect::<Vec<f64>>());
            let radii = entry
                .get("sclera_clip_radius")
                .and_then(Value::as_array)
                .map(|values| values.iter().filter_map(Value::as_f64).collect::<Vec<f64>>());
            let (Some(center), Some(radii)) = (center, radii) else {
                return invalid(format!("Invalid registered {label} iris evidence"));
            };
            let (Some(center_x), Some(center_y)) = (center.first().copied(), center.get(1).copied())
            else {
                return invalid(format!("Invalid registered {label} iris evidence"));
            };
            let (Some(radius_x), Some(radius_y)) = (radii.first().copied(), radii.get(1).copied())
            else {
                return invalid(format!("Invalid registered {label} iris evidence"));
            };
            let blink = controls
                .get(&format!("{label}_blink"))
                .and_then(Value::as_f64)
                .ok_or_else(|| {
                    EyeValidationError::Invalid(format!(
                        "Frame eye_controls has invalid {label}_blink"
                    ))
                })?;
            let radius = (radius_x.min(radius_y) * 0.38).max(4.0);
            let mut dark = 0u64;
            let mut total = 0u64;
            for y in 0..image.height() {
                for x in 0..image.width() {
                    let dx = x as f64 - center_x;
                    let dy = y as f64 - center_y;
                    if dx * dx + dy * dy <= radius * radius {
                        let pixel = image.get_pixel(x, y).0;
                        let luminance =
                            0.299 * pixel[0] as f64 + 0.587 * pixel[1] as f64 + 0.114 * pixel[2] as f64;
                        if luminance < 80.0 {
                            dark += 1;
                        }
                        total += 1;
                    }
                }
            }
            let dark_fraction = if total > 0 { dark as f64 / total as f64 } else { 0.0 };
            if blink <= 0.05 {
                open_dark_fractions.push(dark_fraction);
            }
            if blink >= FULL_CLOSURE_CONTROL {
                closed_dark_fractions.push(dark_fraction);
            }
        }
    }

    let maximum_jump = temporal_differences.iter().cloned().fold(0.0_f64, f64::max);
    let p95_jump = percentile(&temporal_differences, 0.95);
    let minimum_open_dark = open_dark_fractions.iter().cloned().fold(1.0_f64, f64::min);
    let maximum_closed_dark = closed_dark_fractions.iter().cloned().fold(0.0_f64, f64::max);
    let checks = vec![
        check(
            "rendered frame hash and byte binding",
            binding_errors == 0,
            binding_errors.into(),
            "0 mismatches".to_string(),
        ),
        check(
            "rendered eye maximum temporal jump",
            maximum_jump <= MAX_RENDERED_EYE_JUMP,
            maximum_jump.into(),
            format!("<= {MAX_RENDERED_EYE_JUMP}"),
        ),
        check(
            "rendered eye p95 temporal jump",
            p95_jump <= MAX_RENDERED_EYE_P95,
            p95_jump.into(),
            format!("<= {MAX_RENDERED_EYE_P95}"),
        ),
        check(
            "open-eye pupil visibility",
            !open_dark_fractions.is_empty() && minimum_open_dark >= MIN_OPEN_PUPIL_DARK_FRACTION,
            minimum_open_dark.into(),
            format!(">= {MIN_OPEN_PUPIL_DARK_FRACTION} dark fraction"),
        ),
        check(
            "closed-eye iris occlusion",
            !closed_dark_fractions.is_empty()
                && maximum_closed_dark <= MAX_CLOSED_PUPIL_DARK_FRACTION,
            maximum_closed_dark.into(),
            format!("<= {MAX_CLOSED_PUPIL_DARK_FRACTION} dark fraction"),
        ),
    ];
    let measurements = json!({
        "frame_binding_mismatches": binding_errors,
        "maximum_eye_crop_temporal_jump": maximum_jump,
        "p95_eye_crop_temporal_jump": p95_jump,
        "open_eye_sample_count": open_dark_fractions.len(),
        "minimum_open_pupil_dark_fraction": minimum_open_dark,
        "closed_eye_sample_count": closed_dark_fractions.len(),
        "maximum_closed_pupil_dark_fraction": maximum_closed_dark,
        "dark_luminance_threshold": 80,
        "pixel_validation_performed": true,
    });
    Ok((checks, measurements))
}

/// Validate the eye-control lanes of one smooth sequence manifest, optionally
/// against the rendered frames themselves.
pub fn validate_manifest(
    manifest_path: &Path,
    characters_root: &Path,
    frames_root: Option<&Path>,
) -> Result<Value, EyeValidationError> {
    let text = std::fs::read_to_string(manifest_path).map_err(|error| EyeValidationError::Io(error))?;
    let payload: Value = serde_json::from_str(&text)
        .map_err(|error| EyeValidationError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, error)))?;
    if payload.get("style").and_then(Value::as_str) != Some("smooth") {
        return invalid("Eye back-test requires a smooth sequence manifest");
    }
    let character = payload
        .get("character")
        .and_then(Value::as_object)
        .filter(|character| character.get("id").and_then(Value::as_str).is_some())
        .ok_or_else(|| {
            EyeValidationError::Invalid("Sequence manifest has no character identity".to_string())
        })?;
    let character_id = character["id"].as_str().expect("checked above");
    let package = load_character_package(characters_root, character_id)
        .map_err(|error| EyeValidationError::Invalid(error.to_string()))?;
    if character.get("package_sha256").and_then(Value::as_str) != Some(package.package_hash()) {
        return invalid("Sequence character package binding is stale");
    }
    let eye_config = package
        .animation()
        .get("eye_motion")
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    let max_vergence = eye_config["max_vergence"].as_f64().unwrap_or(0.0);

    let frames = payload
        .get("frames")
        .and_then(Value::as_array)
        .filter(|frames| frames.len() >= 4)
        .ok_or_else(|| {
            EyeValidationError::Invalid("Sequence manifest has too few eye-control frames".to_string())
        })?;
    let mut lanes: BTreeMap<String, Vec<f64>> = SIGNED_LANES
        .iter()
        .chain(UNIT_LANES.iter())
        .map(|name| (name.to_string(), Vec::with_capacity(frames.len())))
        .collect();
    let mut fixation_ids: Vec<String> = Vec::with_capacity(frames.len());
    let mut finite_and_bounded = true;
    for (index, frame) in frames.iter().enumerate() {
        let controls = frame
            .get("eye_controls")
            .and_then(Value::as_object)
            .ok_or_else(|| {
                EyeValidationError::Invalid(format!("Frame {index} has no eye_controls object"))
            })?;
        for name in SIGNED_LANES {
            let value = controls
                .get(name)
                .and_then(Value::as_f64)
                .ok_or_else(|| {
                    EyeValidationError::Invalid(format!("Frame {index} has invalid {name}"))
                })?;
            finite_and_bounded &= value.is_finite() && (-1.0..=1.0).contains(&value);
            lanes.entry(name.to_string()).or_default().push(value);
        }
        for name in UNIT_LANES {
            let value = controls
                .get(name)
                .and_then(Value::as_f64)
                .ok_or_else(|| {
                    EyeValidationError::Invalid(format!("Frame {index} has invalid {name}"))
                })?;
            finite_and_bounded &= value.is_finite() && (0.0..=1.0).contains(&value);
            lanes.entry(name.to_string()).or_default().push(value);
        }
        let fixation = controls
            .get("fixation_id")
            .and_then(Value::as_str)
            .filter(|fixation| !fixation.is_empty())
            .ok_or_else(|| {
                EyeValidationError::Invalid(format!("Frame {index} has no fixation_id"))
            })?;
        fixation_ids.push(fixation.to_string());
    }

    let mut smoothness: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    for name in SIGNED_LANES {
        let lane = &lanes[name];
        let first: Vec<f64> = differences(lane, 1).iter().map(|value| value.abs()).collect();
        let second: Vec<f64> = differences(lane, 2).iter().map(|value| value.abs()).collect();
        let third: Vec<f64> = differences(lane, 3).iter().map(|value| value.abs()).collect();
        let mut row = Map::new();
        row.insert(
            "maximum_single_frame_jump".into(),
            first.iter().cloned().fold(0.0_f64, f64::max).into(),
        );
        row.insert("p95_second_difference".into(), percentile(&second, 0.95).into());
        row.insert("p95_third_difference".into(), percentile(&third, 0.95).into());
        smoothness.insert(name.to_string(), row);
    }
    let mut blink_smoothness: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    for name in UNIT_LANES {
        let lane = &lanes[name];
        let first: Vec<f64> = differences(lane, 1).iter().map(|value| value.abs()).collect();
        let second: Vec<f64> = differences(lane, 2).iter().map(|value| value.abs()).collect();
        let third: Vec<f64> = differences(lane, 3).iter().map(|value| value.abs()).collect();
        let mut row = Map::new();
        row.insert(
            "maximum_single_frame_jump".into(),
            first.iter().cloned().fold(0.0_f64, f64::max).into(),
        );
        row.insert("p95_second_difference".into(), percentile(&second, 0.95).into());
        row.insert("p95_third_difference".into(), percentile(&third, 0.95).into());
        blink_smoothness.insert(name.to_string(), row);
    }

    let disparities: Vec<f64> = (0..frames.len())
        .map(|index| lanes["right_gaze_x"][index] - lanes["left_gaze_x"][index])
        .collect();
    let divergence_frames = disparities.iter().filter(|value| **value < -1.0e-9).count();
    let over_converged_frames = disparities
        .iter()
        .filter(|value| **value > max_vergence + 1.0e-9)
        .count();
    let mut independent_frames = 0usize;
    for index in 1..frames.len() {
        let left_x_changed =
            (lanes["left_gaze_x"][index] - lanes["right_gaze_x"][index]
                - (lanes["left_gaze_x"][index - 1] - lanes["right_gaze_x"][index - 1]))
                .abs()
                > 1.0e-6;
        let left_y_changed =
            (lanes["left_gaze_y"][index] - lanes["right_gaze_y"][index]
                - (lanes["left_gaze_y"][index - 1] - lanes["right_gaze_y"][index - 1]))
                .abs()
                > 1.0e-6;
        let blink_changed =
            (lanes["left_blink"][index] - lanes["right_blink"][index]).abs() > 1.0e-6;
        if left_x_changed || left_y_changed || blink_changed {
            independent_frames += 1;
        }
    }
    let gaze_span = GAZE
        .iter()
        .filter_map(|name| lanes.get(*name))
        .map(|values| values.iter().cloned().fold(f64::MIN, f64::max) - values.iter().cloned().fold(f64::MAX, f64::min))
        .fold(0.0_f64, f64::max);
    let full_closure_frames = (0..frames.len())
        .filter(|index| {
            lanes["left_blink"][*index] >= FULL_CLOSURE_CONTROL
                && lanes["right_blink"][*index] >= FULL_CLOSURE_CONTROL
        })
        .count();
    let unique_fixations: std::collections::HashSet<&String> = fixation_ids.iter().collect();

    let smoothness_max = |key: &str| {
        smoothness
            .values()
            .filter_map(|row| row.get(key).and_then(Value::as_f64))
            .fold(0.0_f64, f64::max)
    };
    let blink_smoothness_max = |key: &str| {
        blink_smoothness
            .values()
            .filter_map(|row| row.get(key).and_then(Value::as_f64))
            .fold(0.0_f64, f64::max)
    };
    let mut checks = vec![
        check(
            "finite bounded controls",
            finite_and_bounded,
            Value::Bool(finite_and_bounded),
            "true".to_string(),
        ),
        check(
            "no divergent gaze",
            divergence_frames == 0,
            divergence_frames.into(),
            "0 frames".to_string(),
        ),
        check(
            "bounded convergence",
            over_converged_frames == 0,
            over_converged_frames.into(),
            "0 frames".to_string(),
        ),
        check(
            "independent binocular motion",
            independent_frames > 0,
            independent_frames.into(),
            "> 0 frames".to_string(),
        ),
        check(
            "visible but restrained gaze activity",
            gaze_span >= 0.02,
            gaze_span.into(),
            ">= 0.02 normalized".to_string(),
        ),
        check(
            "multiple fixation targets",
            unique_fixations.len() >= 2,
            unique_fixations.len().into(),
            ">= 2".to_string(),
        ),
        check(
            "opaque full blink opportunity",
            full_closure_frames >= 1,
            full_closure_frames.into(),
            ">= 1 frame".to_string(),
        ),
        check(
            "maximum gaze and lid-follow jump",
            smoothness_max("maximum_single_frame_jump") <= MAX_JUMP,
            smoothness_max("maximum_single_frame_jump").into(),
            format!("<= {MAX_JUMP}"),
        ),
        check(
            "p95 gaze and lid-follow second difference",
            smoothness_max("p95_second_difference") <= MAX_P95_SECOND,
            smoothness_max("p95_second_difference").into(),
            format!("<= {MAX_P95_SECOND}"),
        ),
        check(
            "p95 gaze and lid-follow third difference",
            smoothness_max("p95_third_difference") <= MAX_P95_THIRD,
            smoothness_max("p95_third_difference").into(),
            format!("<= {MAX_P95_THIRD}"),
        ),
        check(
            "maximum blink jump",
            blink_smoothness_max("maximum_single_frame_jump") <= MAX_BLINK_JUMP,
            blink_smoothness_max("maximum_single_frame_jump").into(),
            format!("<= {MAX_BLINK_JUMP}"),
        ),
        check(
            "p95 blink second difference",
            blink_smoothness_max("p95_second_difference") <= MAX_BLINK_P95_SECOND,
            blink_smoothness_max("p95_second_difference").into(),
            format!("<= {MAX_BLINK_P95_SECOND}"),
        ),
        check(
            "p95 blink third difference",
            blink_smoothness_max("p95_third_difference") <= MAX_BLINK_P95_THIRD,
            blink_smoothness_max("p95_third_difference").into(),
            format!("<= {MAX_BLINK_P95_THIRD}"),
        ),
    ];

    let mut pixel_measurements = json!({"pixel_validation_performed": false});
    if let Some(frames_root) = frames_root {
        let (pixel_checks, measurements) =
            rendered_eye_evidence(frames, frames_root, package.registration())?;
        checks.extend(pixel_checks);
        pixel_measurements = measurements;
    }
    let passed = checks.iter().all(|check| check["passed"].as_bool().unwrap_or(false));

    let mut smoothness_json = Map::new();
    for (name, row) in &smoothness {
        smoothness_json.insert(name.clone(), Value::Object(row.clone()));
    }
    let mut blink_smoothness_json = Map::new();
    for (name, row) in &blink_smoothness {
        blink_smoothness_json.insert(name.clone(), Value::Object(row.clone()));
    }
    let mut report = Map::new();
    report.insert("schema_version".into(), 1.into());
    report.insert("character_id".into(), package.character_id().into());
    report.insert("style".into(), "smooth".into());
    report.insert("frame_count".into(), frames.len().into());
    report.insert("passed".into(), Value::Bool(passed));
    report.insert("checks".into(), Value::Array(checks));
    report.insert(
        "measurements".into(),
        json!({
            "smoothness": Value::Object(smoothness_json),
            "blink_smoothness": Value::Object(blink_smoothness_json),
            "divergence_frames": divergence_frames,
            "over_converged_frames": over_converged_frames,
            "independent_frames": independent_frames,
            "gaze_span": gaze_span,
            "unique_fixations": unique_fixations.len(),
            "full_closure_frames": full_closure_frames,
            "rendered_pixels": pixel_measurements,
        }),
    );
    Ok(Value::Object(report))
}

/// Human-readable Markdown summary of one eye back-test report.
pub fn markdown_report(report: &Value) -> String {
    let mut lines = vec![
        "# Smooth eye-motion back-test".to_string(),
        String::new(),
        format!(
            "Result: **{}**",
            if report["passed"].as_bool().unwrap_or(false) { "PASS" } else { "FAIL" }
        ),
        String::new(),
        format!("Character: `{}`  ", report["character_id"].as_str().unwrap_or_default()),
        format!("Frames: `{}`", report["frame_count"]),
        String::new(),
        "| Check | Result | Measured | Expected |".to_string(),
        "|---|---:|---:|---:|".to_string(),
    ];
    if let Some(checks) = report["checks"].as_array() {
        for check in checks {
            let measured = serde_json::to_string(&check["measured"]).unwrap_or_default();
            lines.push(format!(
                "| {} | {} | `{measured}` | `{}` |",
                check["name"].as_str().unwrap_or_default(),
                if check["passed"].as_bool().unwrap_or(false) { "PASS" } else { "FAIL" },
                check["expected"].as_str().unwrap_or_default(),
            ));
        }
    }
    lines.join("\n") + "\n"
}
