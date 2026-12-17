//! Build an isolated RGBA portrait sequence from a registered expression atlas.
//!
//! The source atlas is read-only input. Its uneven 4x4 separators are
//! respected, and the neutral portrait remains the identity layer in every
//! output frame. Only local mouth and eye crops are blended; complete
//! expression tiles are never cross-faded into the portrait.
//!
//! Papier-mache output evaluates the 15 Hz control stream as exact two-frame
//! holds at 30 fps. Smooth output evaluates the same categorical visemes at
//! 30 fps with shape-preserving eased transitions. Both modes write
//! deterministic PNG files and a manifest that binds the input bytes and the
//! ordered frame sequence.

use sha2::Digest;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use image::{ImageBuffer, Luma, Rgba, RgbaImage};
use serde_json::{json, Map, Value};

use avatar_core::{
    animation::{AnimationFrame, HeadControls, MouthControls},
    canonical,
    character::CharacterPackage,
    eyes::EyeControls,
    hash::{lane_phase, sha256_file},
    AnimationEngine,
};

pub const RENDERER_VERSION: &str = "portrait-sequence-v3";
pub const SMOOTH_ADAPTER_VERSION: &str = "registered-atlas-smooth-adapter-v1";
pub const ATLAS_SIZE: (u32, u32) = (1254, 1254);
pub const ATLAS_X_EDGES: [u32; 5] = [0, 331, 631, 932, 1254];
pub const ATLAS_Y_EDGES: [u32; 5] = [0, 315, 624, 933, 1254];
pub const RIG_SIZE: u32 = 640;
pub const NORMALIZED_SIZE: (u32, u32) = (576, 600);
pub const NORMALIZED_OFFSET: (i64, i64) = (32, 20);
pub const BASE_CELL: usize = 0;
pub const BLINK_CELL: usize = 1;
pub const CLOSED_CELL: usize = 11;
pub const FPS: u32 = 30;
pub const PAPIER_CONTROL_HZ: f64 = 15.0;
pub const PAPIER_HOLD_FRAMES: u32 = 2;

/// These regions are deliberately larger than the visible feature. Feathered
/// masks inside each crop provide a soft seam while leaving hair, earrings,
/// shoulders, and the face silhouette entirely on the neutral identity layer.
pub const MOUTH_REGION: (u32, u32, u32, u32) = (160, 295, 480, 515);
pub const EYE_REGION: (u32, u32, u32, u32) = (100, 140, 540, 350);
pub const MOUTH_MASK_BOX: (i32, i32, i32, i32) = (180, 315, 460, 495);
pub const EYE_MASK_BOX: (i32, i32, i32, i32) = (120, 165, 520, 330);

pub const VISEME_TO_CELL: [(&str, usize); 8] = [
    ("closed", 11),
    ("small", 8),
    ("round_o", 9),
    ("round_u", 10),
    ("rest", 0),
    ("teeth", 12),
    ("medium", 15),
    ("wide", 14),
];

pub const VISEME_TO_LEGACY_CONTINUOUS: [(&str, (f64, f64)); 8] = [
    ("closed", (0.0, 0.0)),
    ("small", (0.22, 0.0)),
    ("round_o", (0.88, 0.0)),
    ("round_u", (0.88, 0.0)),
    ("rest", (0.0, 0.0)),
    ("teeth", (0.0, 0.0)),
    ("medium", (0.0, 0.48)),
    ("wide", (0.0, 0.88)),
];

/// Errors raised when registered inputs or sequence output are unsafe or invalid.
#[derive(Debug)]
pub enum PortraitSequenceError {
    Io(std::io::Error),
    Image(image::ImageError),
    Invalid(String),
}

impl std::fmt::Display for PortraitSequenceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PortraitSequenceError::Io(error) => write!(formatter, "{error}"),
            PortraitSequenceError::Image(error) => write!(formatter, "{error}"),
            PortraitSequenceError::Invalid(message) => write!(formatter, "{message}"),
        }
    }
}

impl std::error::Error for PortraitSequenceError {}

impl From<std::io::Error> for PortraitSequenceError {
    fn from(error: std::io::Error) -> Self {
        PortraitSequenceError::Io(error)
    }
}

impl From<image::ImageError> for PortraitSequenceError {
    fn from(error: image::ImageError) -> Self {
        PortraitSequenceError::Image(error)
    }
}

fn invalid<T>(message: impl Into<String>) -> Result<T, PortraitSequenceError> {
    Err(PortraitSequenceError::Invalid(message.into()))
}

fn clamp_finite(value: f64, minimum: f64, maximum: f64) -> Result<f64, PortraitSequenceError> {
    if !value.is_finite() {
        return invalid("Eye engine emitted a non-finite control");
    }
    Ok(value.max(minimum).min(maximum))
}

fn clamp(value: f64, minimum: f64, maximum: f64) -> f64 {
    value.max(minimum).min(maximum)
}

fn smoothstep(value: f64) -> f64 {
    let x = clamp(value, 0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// One control-timeline speech event as consumed by this backend.
#[derive(Debug, Clone)]
pub struct ControlEvent {
    pub time: f64,
    pub viseme: String,
    pub intensity: f64,
    pub declared_cell: Option<i64>,
}

/// Read-only byte snapshot of one immutable input file.
#[derive(Debug, Clone)]
pub struct InputSnapshot {
    pub path: PathBuf,
    pub sha256: String,
    pub bytes: u64,
    pub mtime_ns: i128,
}

pub fn input_snapshot(path: &Path) -> Result<InputSnapshot, PortraitSequenceError> {
    let resolved = path.canonicalize()?;
    if !resolved.is_file() {
        return invalid(format!("Input is not a regular file: {}", resolved.display()));
    }
    let details = std::fs::metadata(&resolved)?;
    let sha256 = sha256_file(&resolved)?;
    Ok(InputSnapshot {
        path: resolved,
        sha256,
        bytes: details.len(),
        mtime_ns: details
            .modified()
            .ok()
            .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_nanos() as i128)
            .unwrap_or(0),
    })
}

pub fn verify_unchanged(
    snapshot: &InputSnapshot,
    label: &str,
) -> Result<(), PortraitSequenceError> {
    let details = std::fs::metadata(&snapshot.path)?;
    let current_hash = sha256_file(&snapshot.path)?;
    let current_mtime = details
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos() as i128)
        .unwrap_or(0);
    if details.len() != snapshot.bytes
        || current_mtime != snapshot.mtime_ns
        || current_hash != snapshot.sha256
    {
        return invalid(format!(
            "{label} changed while rendering: {}",
            snapshot.path.display()
        ));
    }
    Ok(())
}

fn canonical_payload_sha256(payload: &Value, excluded_key: Option<&str>) -> String {
    match excluded_key {
        Some(key) => canonical::canonical_sha256_without_key(payload, key),
        None => canonical::canonical_sha256(payload),
    }
}

/// Load a control timeline for the categorical portrait backend.
/// The parsed timeline document, its events, and normalization-mismatch counts.
pub type LoadedTimeline = (Value, Vec<ControlEvent>, BTreeMap<String, u64>);

/// Per-eye registered geometry entries.
pub type EyeEntries = (BTreeMap<String, f64>, BTreeMap<String, f64>);

pub fn load_timeline(path: &Path) -> Result<LoadedTimeline, PortraitSequenceError> {
    let text = std::fs::read_to_string(path)?;
    let payload: Value = serde_json::from_str(&text)
        .map_err(|error| PortraitSequenceError::Invalid(format!("Cannot read control timeline {path:?}: {error}")))?;
    if !payload.is_object() {
        return invalid("Control timeline root must be a JSON object");
    }

    let declared_hash = payload["control_timeline_sha256"].as_str();
    let computed_hash = canonical_payload_sha256(&payload, Some("control_timeline_sha256"));
    if let Some(declared_hash) = declared_hash
        && declared_hash != computed_hash {
            return invalid(format!(
                "Control timeline semantic hash does not match its payload: declared={declared_hash:?}, computed={computed_hash}"
            ));
        }

    let raw_events = payload["events"].as_array().filter(|events| !events.is_empty());
    let Some(raw_events) = raw_events else {
        return invalid("Control timeline must contain a non-empty events array");
    };

    let mut events = Vec::with_capacity(raw_events.len());
    let mut previous_time = f64::NEG_INFINITY;
    let mut cell_mismatches = 0u64;
    let mut continuous_mismatches = 0u64;
    for (index, raw_event) in raw_events.iter().enumerate() {
        let Some(raw_event) = raw_event.as_object() else {
            return invalid(format!("Control event {index} must be a JSON object"));
        };
        let Some(viseme) = raw_event.get("viseme").and_then(Value::as_str) else {
            return invalid(format!("Control event {index} has unknown viseme"));
        };
        if !VISEME_TO_CELL.iter().any(|(name, _)| *name == viseme) {
            return invalid(format!("Control event {index} has unknown viseme: {viseme:?}"));
        }
        let time_seconds = raw_event
            .get("time")
            .and_then(Value::as_f64)
            .ok_or_else(|| {
                PortraitSequenceError::Invalid(format!(
                    "Control event {index} has invalid numeric fields"
                ))
            })?;
        let intensity = raw_event
            .get("intensity")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        if !time_seconds.is_finite() || time_seconds < 0.0 || time_seconds < previous_time {
            return invalid(format!(
                "Control event {index} has non-monotonic time: {time_seconds:?}"
            ));
        }
        if !intensity.is_finite() {
            return invalid(format!(
                "Control event {index} has non-finite intensity"
            ));
        }
        previous_time = time_seconds;
        let declared_cell = match raw_event.get("cell") {
            None | Some(Value::Null) => None,
            Some(cell) => {
                let cell = cell.as_i64().ok_or_else(|| {
                    PortraitSequenceError::Invalid(format!(
                        "Control event {index} has invalid cell"
                    ))
                })?;
                if Some(cell)
                    != VISEME_TO_CELL
                        .iter()
                        .find(|(name, _)| *name == viseme)
                        .map(|(_, index)| *index as i64)
                {
                    cell_mismatches += 1;
                }
                Some(cell)
            }
        };
        if raw_event.contains_key("mouth_round") || raw_event.contains_key("mouth_wide") {
            let (expected_round, expected_wide) = VISEME_TO_LEGACY_CONTINUOUS
                .iter()
                .find(|(name, _)| *name == viseme)
                .map(|(_, values)| *values)
                .expect("viseme is validated above");
            let measured_round = raw_event.get("mouth_round").and_then(Value::as_f64).unwrap_or(0.0);
            let measured_wide = raw_event.get("mouth_wide").and_then(Value::as_f64).unwrap_or(0.0);
            if !is_close(measured_round, expected_round, 1.0e-6)
                || !is_close(measured_wide, expected_wide, 1.0e-6)
            {
                continuous_mismatches += 1;
            }
        }
        events.push(ControlEvent {
            time: time_seconds,
            viseme: viseme.to_string(),
            intensity: intensity.clamp(0.0, 1.0),
            declared_cell,
        });
    }

    let duration = payload["duration"].as_f64().ok_or_else(|| {
        PortraitSequenceError::Invalid("Control timeline duration must be numeric".to_string())
    })?;
    if !duration.is_finite() || duration <= 0.0 {
        return invalid(format!(
            "Control timeline duration must be positive: {duration:?}"
        ));
    }
    if events.last().map(|event| event.time).unwrap_or(0.0) > duration + 1.0 / f64::from(FPS) {
        return invalid("Last control event occurs after the declared duration");
    }
    let mismatches = BTreeMap::from([
        ("declared_cell".to_string(), cell_mismatches),
        ("ignored_legacy_continuous".to_string(), continuous_mismatches),
    ]);
    Ok((payload, events, mismatches))
}

fn is_close(a: f64, b: f64, tolerance: f64) -> bool {
    (a - b).abs() <= tolerance
}

fn visible_content(tile: RgbaImage, cell_index: usize) -> Result<RgbaImage, PortraitSequenceError> {
    let alpha = |x: u32, y: u32| tile.get_pixel(x, y).0[3];
    let mut top = u32::MAX;
    let mut bottom = 0u32;
    let mut left = u32::MAX;
    let mut right = 0u32;
    for y in 0..tile.height() {
        for x in 0..tile.width() {
            if alpha(x, y) > 8 {
                top = top.min(y);
                bottom = y + 1;
                left = left.min(x);
                right = x + 1;
            }
        }
    }
    if top == u32::MAX {
        return invalid(format!("Atlas cell {cell_index} contains no visible pixels"));
    }
    let mut content = image::imageops::crop(&mut tile.clone(), left, top, right - left, bottom - top).to_image();
    for pixel in content.pixels_mut() {
        if pixel.0[3] <= 8 {
            *pixel = Rgba([0, 0, 0, 0]);
        }
    }
    Ok(content)
}

/// Load and normalize the sixteen registered atlas cells.
pub fn load_registered_cells(
    atlas_path: &Path,
) -> Result<Vec<RgbaImage>, PortraitSequenceError> {
    let atlas = image::open(atlas_path)?.to_rgba8();
    if (atlas.width(), atlas.height()) != ATLAS_SIZE {
        return invalid(format!(
            "Registered atlas geometry must be exactly {}x{}; received {}x{}",
            ATLAS_SIZE.0,
            ATLAS_SIZE.1,
            atlas.width(),
            atlas.height()
        ));
    }

    let mut cells = Vec::with_capacity(16);
    for row in 0..4u32 {
        for column in 0..4u32 {
            let index = (row * 4 + column) as usize;
            // The supplied registration has separators of different widths.
            // Cropping by width / 4 would cut or offset several expressions.
            let raw = image::imageops::crop(
                &mut atlas.clone(),
                ATLAS_X_EDGES[column as usize],
                ATLAS_Y_EDGES[row as usize],
                ATLAS_X_EDGES[(column + 1) as usize] - ATLAS_X_EDGES[column as usize],
                ATLAS_Y_EDGES[(row + 1) as usize] - ATLAS_Y_EDGES[row as usize],
            )
            .to_image();
            let content = visible_content(raw, index)?;
            let normalized = image::imageops::resize(
                &content,
                NORMALIZED_SIZE.0,
                NORMALIZED_SIZE.1,
                image::imageops::FilterType::Lanczos3,
            );
            let mut canvas = RgbaImage::new(RIG_SIZE, RIG_SIZE);
            alpha_composite_at(&mut canvas, &normalized, NORMALIZED_OFFSET.0, NORMALIZED_OFFSET.1);
            cells.push(canvas);
        }
    }
    Ok(cells)
}

/// Pillow-style alpha "over" compositing of `source` onto `destination`.
pub fn alpha_composite_at(destination: &mut RgbaImage, source: &RgbaImage, offset_x: i64, offset_y: i64) {
    for (sy, dy) in (0..source.height()).map(|sy| (sy, sy as i64 + offset_y)) {
        let (sy, dy) = if dy < 0 || dy >= destination.height() as i64 {
            continue;
        } else {
            (sy, dy as u32)
        };
        for sx in 0..source.width() {
            let dx = sx as i64 + offset_x;
            if dx < 0 || dx >= destination.width() as i64 {
                continue;
            }
            let source_pixel = source.get_pixel(sx, sy).0;
            let destination_pixel = destination.get_pixel(dx as u32, dy).0;
            let composited = alpha_over(destination_pixel, source_pixel);
            destination.put_pixel(dx as u32, dy, Rgba(composited));
        }
    }
}

/// Standard "over" compositing with the divisor baked in.
fn alpha_over(bottom: [u8; 4], top: [u8; 4]) -> [u8; 4] {
    let top_alpha = top[3] as u32;
    let bottom_alpha = bottom[3] as u32;
    let out_alpha = top_alpha + (bottom_alpha * (255 - top_alpha) + 127) / 255;
    if out_alpha == 0 {
        return [0, 0, 0, 0];
    }
    let mut output = [0u8; 4];
    for channel in 0..3 {
        let premultiplied_top = top[channel] as u32 * top_alpha;
        let premultiplied_bottom =
            bottom[channel] as u32 * bottom_alpha * (255 - top_alpha);
        let premultiplied = premultiplied_top + (premultiplied_bottom + 127) / 255;
        output[channel] = ((premultiplied + out_alpha / 2) / out_alpha).min(255) as u8;
    }
    output[3] = out_alpha.min(255) as u8;
    output
}

/// Pillow-style `Image.blend`: linear mix of every channel including alpha.
pub fn blend_images(first: &RgbaImage, second: &RgbaImage, amount: f64) -> RgbaImage {
    let mut output = RgbaImage::new(first.width(), first.height());
    for (x, y, first_pixel) in first.enumerate_pixels() {
        let second_pixel = second.get_pixel(x, y).0;
        let first_pixel = first_pixel.0;
        let mixed: [u8; 4] = std::array::from_fn(|channel| {
            let value =
                first_pixel[channel] as f64 + (second_pixel[channel] as f64 - first_pixel[channel] as f64) * amount;
            value.round().clamp(0.0, 255.0) as u8
        });
        output.put_pixel(x, y, Rgba(mixed));
    }
    output
}

/// Pillow-style `paste(patch, box, mask)`: per-channel interpolation of
/// `patch` into `image` weighted by a luminance mask.
pub fn paste_masked(
    image: &mut RgbaImage,
    patch: &RgbaImage,
    region: (u32, u32),
    mask: &ImageBuffer<Luma<u8>, Vec<u8>>,
) {
    for (local_x, local_y, mask_pixel) in mask.enumerate_pixels() {
        let x = region.0 + local_x;
        let y = region.1 + local_y;
        if x >= image.width() || y >= image.height() {
            continue;
        }
        let weight = mask_pixel.0[0] as f64 / 255.0;
        if weight == 0.0 {
            continue;
        }
        let patch_pixel = patch.get_pixel(local_x, local_y).0;
        let image_pixel = image.get_pixel(x, y).0;
        let blended: [u8; 4] = std::array::from_fn(|channel| {
            let value = image_pixel[channel] as f64
                + (patch_pixel[channel] as f64 - image_pixel[channel] as f64) * weight;
            value.round().clamp(0.0, 255.0) as u8
        });
        image.put_pixel(x, y, Rgba(blended));
    }
}

fn soft_rounded_mask(
    box_rect: (i32, i32, i32, i32),
    radius: f64,
    feather: f64,
) -> ImageBuffer<Luma<u8>, Vec<u8>> {
    let mut mask = ImageBuffer::from_pixel(RIG_SIZE, RIG_SIZE, Luma([0u8]));
    let (x0, y0, x1, y1) = box_rect;
    let radius = radius.min((x1 - x0).min(y1 - y0) as f64 / 2.0) as i32;
    // Filled body plus quarter-circle corners.
    imageproc::drawing::draw_filled_rect_mut(
        &mut mask,
        imageproc::rect::Rect::at(x0, y0 + radius)
            .of_size((x1 - x0) as u32, (y1 - y0 - 2 * radius) as u32),
        Luma([255]),
    );
    imageproc::drawing::draw_filled_rect_mut(
        &mut mask,
        imageproc::rect::Rect::at(x0 + radius, y0)
            .of_size((x1 - x0 - 2 * radius) as u32, (y1 - y0) as u32),
        Luma([255]),
    );
    for (center_x, center_y) in [
        (x0 + radius, y0 + radius),
        (x1 - radius, y0 + radius),
        (x0 + radius, y1 - radius),
        (x1 - radius, y1 - radius),
    ] {
        imageproc::drawing::draw_filled_ellipse_mut(
            &mut mask,
            (center_x, center_y),
            radius,
            radius,
            Luma([255]),
        );
    }
    blur_luma(&mask, feather)
}

fn blur_luma(image: &ImageBuffer<Luma<u8>, Vec<u8>>, sigma: f64) -> ImageBuffer<Luma<u8>, Vec<u8>> {
    image::imageops::blur(image, sigma as f32)
}

fn local_mask(
    full_mask: &ImageBuffer<Luma<u8>, Vec<u8>>,
    region: (u32, u32, u32, u32),
) -> ImageBuffer<Luma<u8>, Vec<u8>> {
    image::imageops::crop(
        &mut full_mask.clone(),
        region.0,
        region.1,
        region.2 - region.0,
        region.3 - region.1,
    )
    .to_image()
}

fn registered_eye_entries(
    package: &CharacterPackage,
) -> Result<EyeEntries, PortraitSequenceError> {
    let registration = package.registration();
    let entries = registration["feature_regions"]["eyes"]
        .as_object()
        .ok_or_else(|| {
            PortraitSequenceError::Invalid(
                "Character package has incomplete registered eye geometry".to_string(),
            )
        })?;
    let mut pair = Vec::new();
    for label in ["left_iris", "right_iris"] {
        let entry = entries.get(label).and_then(Value::as_object).ok_or_else(|| {
            PortraitSequenceError::Invalid(
                "Character package has incomplete registered eye geometry".to_string(),
            )
        })?;
        let mut values = BTreeMap::new();
        for key in ["sclera_clip_center", "sclera_clip_radius", "maximum_translation"] {
            let pair_value = entry.get(key).and_then(Value::as_array).ok_or_else(|| {
                PortraitSequenceError::Invalid(format!(
                    "Character eye has invalid {key}"
                ))
            })?;
            if pair_value.len() != 2 || pair_value.iter().any(|item| item.as_f64().is_none()) {
                return invalid(format!("Character eye has invalid {key}"));
            }
            for (offset, item) in pair_value.iter().enumerate() {
                values.insert(format!("{key}.{offset}"), item.as_f64().unwrap_or(0.0));
            }
        }
        let center_x = values["sclera_clip_center.0"];
        let center_y = values["sclera_clip_center.1"];
        let radius_x = values["sclera_clip_radius.0"];
        let radius_y = values["sclera_clip_radius.1"];
        if radius_x <= 0.0 || radius_y <= 0.0 {
            return invalid("Character eye has invalid sclera radius");
        }
        if !(radius_x..=(f64::from(RIG_SIZE) - radius_x)).contains(&center_x) {
            return invalid("Character eye exceeds the horizontal rig bounds");
        }
        if !(radius_y..=(f64::from(RIG_SIZE) - radius_y)).contains(&center_y) {
            return invalid("Character eye exceeds the vertical rig bounds");
        }
        pair.push(values);
    }
    let right = pair.pop().expect("right iris");
    let left = pair.pop().expect("left iris");
    Ok((left, right))
}

fn almond_mask(entry: &BTreeMap<String, f64>, feather: f64) -> ImageBuffer<Luma<u8>, Vec<u8>> {
    let center_x = entry["sclera_clip_center.0"];
    let center_y = entry["sclera_clip_center.1"];
    let radius_x = entry["sclera_clip_radius.0"];
    let radius_y = entry["sclera_clip_radius.1"];
    let points: Vec<(i32, i32)> = [
        (center_x - radius_x, center_y),
        (center_x - radius_x * 0.78, center_y - radius_y * 0.54),
        (center_x, center_y - radius_y),
        (center_x + radius_x * 0.78, center_y - radius_y * 0.54),
        (center_x + radius_x, center_y),
        (center_x + radius_x * 0.78, center_y + radius_y * 0.55),
        (center_x, center_y + radius_y),
        (center_x - radius_x * 0.78, center_y + radius_y * 0.55),
    ]
    .iter()
    .map(|(x, y)| (x.round() as i32, y.round() as i32))
    .collect();
    let mut mask = ImageBuffer::from_pixel(RIG_SIZE, RIG_SIZE, Luma([0u8]));
    imageproc::drawing::draw_polygon_mut(
        &mut mask,
        &points
            .iter()
            .map(|(x, y)| imageproc::point::Point::new(*x, *y))
            .collect::<Vec<_>>(),
        Luma([240]),
    );
    blur_luma(&mask, feather)
}

fn eyelid_mask(entry: &BTreeMap<String, f64>, feather: f64) -> ImageBuffer<Luma<u8>, Vec<u8>> {
    let center_x = entry["sclera_clip_center.0"];
    let center_y = entry["sclera_clip_center.1"];
    let radius_x = entry["sclera_clip_radius.0"];
    let radius_y = entry["sclera_clip_radius.1"];
    let mut mask = ImageBuffer::from_pixel(RIG_SIZE, RIG_SIZE, Luma([0u8]));
    imageproc::drawing::draw_filled_ellipse_mut(
        &mut mask,
        (center_x.round() as i32, center_y.round() as i32),
        (radius_x * 1.20).round() as i32,
        (radius_y * 1.45).round() as i32,
        Luma([245]),
    );
    blur_luma(&mask, feather)
}

/// Return a shrinking opaque aperture instead of a translucent dissolve.
fn eye_opening_mask(
    entry: &BTreeMap<String, f64>,
    closure: f64,
    feather: f64,
) -> ImageBuffer<Luma<u8>, Vec<u8>> {
    let closure = clamp(closure, 0.0, 1.0);
    let mut mask = ImageBuffer::from_pixel(RIG_SIZE, RIG_SIZE, Luma([0u8]));
    // Once the remaining opening is only a narrow contact slit, fade that
    // slit continuously into the opaque lid. This avoids both a hard closure
    // snap and a one-pixel flash of sclera at the blink peak.
    let mut contact_alpha = 255.0;
    if closure > 0.88 {
        contact_alpha = 255.0 * (1.0 - smoothstep((closure - 0.88) / 0.09));
    }
    let contact_alpha = contact_alpha.round() as u8;
    if contact_alpha == 0 {
        return mask;
    }
    let center_x = entry["sclera_clip_center.0"];
    let center_y = entry["sclera_clip_center.1"];
    let radius_x = entry["sclera_clip_radius.0"];
    let radius_y = entry["sclera_clip_radius.1"];
    let openness = 1.0 - closure;
    let horizontal = radius_x * (0.88 + 0.12 * openness);
    let upper = radius_y * openness.powf(0.82);
    let lower = radius_y * openness.powf(0.66);
    let points: Vec<imageproc::point::Point<i32>> = [
        (center_x - horizontal, center_y),
        (center_x - horizontal * 0.78, center_y - upper * 0.54),
        (center_x, center_y - upper),
        (center_x + horizontal * 0.78, center_y - upper * 0.54),
        (center_x + horizontal, center_y),
        (center_x + horizontal * 0.78, center_y + lower * 0.55),
        (center_x, center_y + lower),
        (center_x - horizontal * 0.78, center_y + lower * 0.55),
    ]
    .iter()
    .map(|(x, y)| imageproc::point::Point::new(x.round() as i32, y.round() as i32))
    .collect();
    imageproc::drawing::draw_polygon_mut(&mut mask, &points, Luma([contact_alpha]));
    blur_luma(&mask, feather)
}

fn warp_affine(
    portrait: &RgbaImage,
    coefficients: [f64; 6],
) -> RgbaImage {
    let [a, b, c, d, e, f] = coefficients;
    let projection = imageproc::geometric_transformations::Projection::from_matrix([
        a as f32, b as f32, c as f32, d as f32, e as f32, f as f32, 0.0, 0.0, 1.0,
    ])
    .expect("affine coefficients are invertible");
    imageproc::geometric_transformations::warp(
        portrait,
        &projection,
        imageproc::geometric_transformations::Interpolation::Bicubic,
        Rgba([0, 0, 0, 0]),
    )
}

fn translated_eye_interior(
    portrait: &RgbaImage,
    entry: &BTreeMap<String, f64>,
    gaze_x: f64,
    gaze_y: f64,
) -> Result<RgbaImage, PortraitSequenceError> {
    let maximum_x = entry["maximum_translation.0"];
    let maximum_y = entry["maximum_translation.1"];
    let translate_x = clamp_finite(gaze_x, -1.0, 1.0)? * maximum_x;
    let translate_y = clamp_finite(gaze_y, -1.0, 1.0)? * maximum_y;
    Ok(warp_affine(
        portrait,
        [1.0, 0.0, -translate_x, 0.0, 1.0, -translate_y],
    ))
}

/// Apply independent gaze and lids strictly inside registered eye masks.
pub fn apply_eye_controls(
    portrait: &RgbaImage,
    closed_portrait: &RgbaImage,
    package: &CharacterPackage,
    controls: &EyeControls,
) -> Result<RgbaImage, PortraitSequenceError> {
    let (left, right) = registered_eye_entries(package)?;
    let mut controlled = portrait.clone();
    for (entry, gaze_x, gaze_y) in [
        (&left, controls.left_gaze_x, controls.left_gaze_y),
        (&right, controls.right_gaze_x, controls.right_gaze_y),
    ] {
        let shifted = translated_eye_interior(portrait, entry, gaze_x, gaze_y)?;
        paste_masked(&mut controlled, &shifted, (0, 0), &almond_mask(entry, 3.0));
    }
    for (entry, blink, lid_follow) in [
        (&left, controls.left_blink, controls.left_lid_follow),
        (&right, controls.right_blink, controls.right_lid_follow),
    ] {
        // Downward gaze naturally lowers the upper lid a few percent. This is
        // deliberately much weaker than the authored blink envelope.
        let follow_closure = lid_follow_closure(lid_follow)?;
        let blink_value = clamp_finite(blink, 0.0, 1.0)?;
        // Ease the final quarter of the blink toward opaque contact without a
        // threshold snap. The engine's left/right timing remains independent.
        let visual_blink = visual_blink_closure(blink_value)?;
        let closure = visual_blink.max(follow_closure);
        // The atlas has no authored intermediate lid-follow poses. Preserve
        // tiny lid-follow values in the reusable control stream, but avoid
        // projecting a closed-sprite rim into an otherwise open 2.5D eye.
        if closure < 0.035 {
            continue;
        }
        // Build the lid as true occlusion: start from the closed-eye sprite
        // and expose the still-opaque open eye through a shrinking aperture.
        // A regular alpha crossfade makes the iris visibly shine through skin.
        let mut eyelid = closed_portrait.clone();
        paste_masked(&mut eyelid, &controlled, (0, 0), &eye_opening_mask(entry, closure, 1.6));
        paste_masked(&mut controlled, &eyelid, (0, 0), &eyelid_mask(entry, 6.0));
    }
    Ok(controlled)
}

/// Map the engine's +Y-up convention to this upper-lid occlusion adapter.
pub fn lid_follow_closure(lid_follow: f64) -> Result<f64, PortraitSequenceError> {
    Ok(clamp_finite(lid_follow, -1.0, 1.0)?.min(0.0).abs() * 0.06)
}

/// Continuously approach full visual contact near the blink peak.
pub fn visual_blink_closure(blink: f64) -> Result<f64, PortraitSequenceError> {
    let value = clamp_finite(blink, 0.0, 1.0)?;
    if value <= 0.75 {
        return Ok(value);
    }
    let finish = smoothstep((value - 0.75) / 0.25);
    Ok(value + (1.0 - value) * finish)
}

/// Return a restrained, categorical mouth target strength.
pub fn mouth_strength(event: &ControlEvent) -> f64 {
    if event.viseme == "closed" {
        return 0.0;
    }
    if event.viseme == "rest" {
        return 0.18;
    }
    let floor: f64 = match event.viseme.as_str() {
        "small" => 0.42,
        "teeth" => 0.48,
        "round_u" => 0.54,
        "round_o" => 0.62,
        "medium" => 0.58,
        "wide" => 0.64,
        _ => 0.18,
    };
    (floor + event.intensity * (0.94 - floor)).min(0.94)
}

fn registered_viseme_cells(
    package: &CharacterPackage,
) -> Result<BTreeMap<String, usize>, PortraitSequenceError> {
    let registration = package.registration();
    let raw = registration
        .get("viseme_cells")
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    let Some(raw) = raw.as_object() else {
        return invalid("Character registration has an incomplete viseme cell map");
    };
    if raw.len() != VISEME_TO_CELL.len()
        || !VISEME_TO_CELL.iter().all(|(name, _)| raw.contains_key(*name))
    {
        return invalid("Character registration has an incomplete viseme cell map");
    }
    let mut result = BTreeMap::new();
    for (name, _) in VISEME_TO_CELL {
        let index = raw[name]
            .as_i64()
            .ok_or_else(|| {
                PortraitSequenceError::Invalid(
                    "Character registration has a non-integer viseme cell".to_string(),
                )
            })?;
        if !(0..16).contains(&index) {
            return invalid("Character viseme cell index exceeds the 4x4 atlas");
        }
        result.insert(name.to_string(), index as usize);
    }
    let mut distinct = result.values().cloned().collect::<Vec<usize>>();
    distinct.sort();
    distinct.dedup();
    if distinct.len() != result.len() {
        return invalid("Character viseme cells must be distinct");
    }
    Ok(result)
}

fn event_mouth_patch(
    cells: &[RgbaImage],
    event: &ControlEvent,
    viseme_cells: &BTreeMap<String, usize>,
) -> Result<RgbaImage, PortraitSequenceError> {
    let closed_cell = viseme_cells["closed"];
    let closed = crop_region(&cells[closed_cell], MOUTH_REGION);
    if event.viseme == "closed" {
        return Ok(closed);
    }
    let target_cell = *viseme_cells
        .get(&event.viseme)
        .ok_or_else(|| PortraitSequenceError::Invalid("unregistered viseme".to_string()))?;
    let target = crop_region(&cells[target_cell], MOUTH_REGION);
    Ok(blend_images(&closed, &target, mouth_strength(event)))
}

fn crop_region(image: &RgbaImage, region: (u32, u32, u32, u32)) -> RgbaImage {
    image::imageops::crop(
        &mut image.clone(),
        region.0,
        region.1,
        region.2 - region.0,
        region.3 - region.1,
    )
    .to_image()
}

/// Translate continuous rig channels into this atlas backend's strength.
pub fn mouth_departure(controls: &MouthControls) -> Result<f64, PortraitSequenceError> {
    if controls.lip_close >= 0.95 && controls.jaw_open <= 0.05 {
        return Ok(0.0);
    }
    let shape = controls
        .fields()
        .iter()
        .filter(|(name, _)| *name != "lip_close")
        .map(|(name, value)| {
            let scale = match *name {
                "jaw_open" => 1.0,
                "lip_round" | "lip_wide" | "tongue_show" => 0.92,
                "upper_lip_raise" => 0.72,
                "lower_lip_depress" => 0.78,
                "teeth_show" => 0.88,
                _ => 0.0,
            };
            value * scale
        })
        .fold(0.0_f64, f64::max);
    let rest_departure = 0.16 * (1.0 - controls.lip_close);
    clamp_finite(rest_departure.max(shape), 0.0, 0.96)
}

/// Adapt one engine mouth pose onto registered categorical atlas cells.
///
/// The engine owns coarticulation and continuous deformation controls. This
/// 2.5D backend retains categorical cell selection to preserve authored mouth
/// topology, blends only the adjacent engine-selected pair, and uses the
/// continuous mouth lanes to determine departure from full closure.
pub fn animation_mouth_patch(
    cells: &[RgbaImage],
    frame: &AnimationFrame,
    package: &CharacterPackage,
) -> Result<RgbaImage, PortraitSequenceError> {
    let raw_cells = registered_viseme_cells(package)?;
    let primary_cell = *raw_cells.get(frame.primary_viseme).ok_or_else(|| {
        PortraitSequenceError::Invalid("Animation frame references an unregistered viseme".to_string())
    })?;
    let secondary_cell = *raw_cells.get(frame.secondary_viseme).ok_or_else(|| {
        PortraitSequenceError::Invalid("Animation frame references an unregistered viseme".to_string())
    })?;
    let closed_cell = raw_cells["closed"];
    if primary_cell >= cells.len() || secondary_cell >= cells.len() || closed_cell >= cells.len() {
        return invalid("Character viseme cell index exceeds the registered atlas");
    }

    let closed = crop_region(&cells[closed_cell], MOUTH_REGION);
    let departure = mouth_departure(&frame.mouth)?;
    if departure <= 0.0 {
        return Ok(closed);
    }
    let primary = crop_region(&cells[primary_cell], MOUTH_REGION);
    let secondary = crop_region(&cells[secondary_cell], MOUTH_REGION);
    let target = blend_images(&primary, &secondary, clamp_finite(frame.viseme_mix, 0.0, 1.0)?);
    Ok(blend_images(&closed, &target, departure))
}

/// Natural asymmetric close/hold/open envelope, localized to the eyes.
pub fn smooth_blink_strength(time_seconds: f64, centers: &[f64]) -> f64 {
    let mut maximum = 0.0_f64;
    for center in centers {
        let start = center - 0.070;
        let full_close = center - 0.010;
        let release = center + 0.020;
        let end = center + 0.105;
        let value = if start <= time_seconds && time_seconds < full_close {
            smoothstep((time_seconds - start) / (full_close - start))
        } else if full_close <= time_seconds && time_seconds <= release {
            1.0
        } else if release < time_seconds && time_seconds <= end {
            1.0 - smoothstep((time_seconds - release) / (end - release))
        } else {
            0.0
        };
        maximum = maximum.max(value);
    }
    maximum
}

fn compose_portrait(
    cells: &[RgbaImage],
    mouth_patch: &RgbaImage,
    mouth_mask: &ImageBuffer<Luma<u8>, Vec<u8>>,
    eye_mask: &ImageBuffer<Luma<u8>, Vec<u8>>,
    blink_strength: f64,
    character_package: Option<&CharacterPackage>,
    eye_controls: Option<&EyeControls>,
) -> Result<RgbaImage, PortraitSequenceError> {
    let mut portrait = cells[BASE_CELL].clone();
    paste_masked(&mut portrait, mouth_patch, (MOUTH_REGION.0, MOUTH_REGION.1), mouth_mask);
    if let Some(eye_controls) = eye_controls {
        let Some(character_package) = character_package else {
            return invalid("Smooth eye controls require a character package");
        };
        return apply_eye_controls(&portrait, &cells[BLINK_CELL], character_package, eye_controls);
    }
    if blink_strength > 0.0 {
        let open_eyes = crop_region(&cells[BASE_CELL], EYE_REGION);
        let closed_eyes = crop_region(&cells[BLINK_CELL], EYE_REGION);
        let eye_patch = if blink_strength >= 0.995 {
            closed_eyes
        } else {
            blend_images(&open_eyes, &closed_eyes, blink_strength)
        };
        paste_masked(&mut portrait, &eye_patch, (EYE_REGION.0, EYE_REGION.1), eye_mask);
    }
    Ok(portrait)
}

/// Deterministic fixed paper-pulp luminance field; it never flickers per frame.
///
/// The reference implementation used a library random stream; this backend
/// keeps the identical field recipe but drives it from the project's own
/// deterministic split-mix generator so the output depends only on the seed.
struct DeterministicNoise(u64);

impl DeterministicNoise {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E3779B97F4A7C15);
        let mut state = self.0;
        state = (state ^ (state >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
        state = (state ^ (state >> 27)).wrapping_mul(0x94D049BB133111EB);
        state ^ (state >> 31)
    }

    fn uniform(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    fn normal(&mut self) -> f64 {
        let u1 = self.uniform().max(1.0e-12);
        let u2 = self.uniform();
        (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
    }
}

fn paper_texture(size: u32, seed: u64) -> Vec<f64> {
    let mut randomizer = DeterministicNoise(seed ^ 0x5041_5045);
    let mut fine = vec![0.0_f64; (size * size) as usize];
    for value in fine.iter_mut() {
        *value = randomizer.normal();
    }
    let mut coarse_small = vec![0.0_f64; 40 * 40];
    for value in coarse_small.iter_mut() {
        *value = randomizer.normal();
    }
    let coarse_u8 = ImageBuffer::from_fn(40, 40, |x, y| {
        let value = (coarse_small[(y * 40 + x) as usize] + 3.0) * (255.0 / 6.0);
        Luma([value.clamp(0.0, 255.0) as u8])
    });
    let coarse = image::imageops::resize(
        &coarse_u8,
        size,
        size,
        image::imageops::FilterType::CatmullRom,
    );
    // Fine fibers are directional: a lightly blurred difference field produces
    // a tactile, non-digital grain without repainting facial features.
    let mut texture = vec![0.0_f64; (size * size) as usize];
    for y in 0..size as usize {
        for x in 0..size as usize {
            let coarse_value =
                (coarse.get_pixel(x as u32, y as u32).0[0] as f64 - 127.5) / 42.5;
            let fine_value = fine[y * size as usize + x];
            let rolled_row = fine[((y + 2) % size as usize) * size as usize + x];
            let rolled_column = fine[y * size as usize + (x + 2) % size as usize];
            let fibers = (rolled_column - rolled_row) * 0.12;
            texture[y * size as usize + x] =
                1.0 + coarse_value * 0.020 + fine_value * 0.012 + fibers * 0.028;
        }
    }
    texture
}

fn apply_paper_surface(portrait: &RgbaImage, texture: &[f64]) -> RgbaImage {
    let size = portrait.width();
    let mut result = portrait.clone();
    for (x, y, pixel) in result.enumerate_pixels_mut() {
        let source = pixel.0;
        let alpha = source[3];
        let mut rgb = [0.0_f64; 3];
        for channel in 0..3 {
            rgb[channel] = ((source[channel] as f64 - 127.5) * 0.965 + 131.5).clamp(0.0, 255.0);
            rgb[channel] *= texture[(y * size + x) as usize];
        }
        *pixel = Rgba([
            rgb[0].clamp(0.0, 255.0) as u8,
            rgb[1].clamp(0.0, 255.0) as u8,
            rgb[2].clamp(0.0, 255.0) as u8,
            alpha,
        ]);
    }
    desaturate(&result, 0.94)
}

/// Pillow's `ImageEnhance.Color`: linear blend toward per-pixel luminance.
fn desaturate(image: &RgbaImage, factor: f64) -> RgbaImage {
    let mut result = image.clone();
    for (_, _, pixel) in result.enumerate_pixels_mut() {
        let source = pixel.0;
        let luma = 0.299 * source[0] as f64 + 0.587 * source[1] as f64 + 0.114 * source[2] as f64;
        let channels: [u8; 4] = std::array::from_fn(|channel| {
            if channel == 3 {
                return source[3];
            }
            let value = luma + (source[channel] as f64 - luma) * factor;
            value.round().clamp(0.0, 255.0) as u8
        });
        *pixel = Rgba(channels);
    }
    result
}

/// Restrained secondary motion per style on the presentation clock.
pub fn motion(
    style: &str,
    time_seconds: f64,
    intensity: f64,
    seed: u64,
) -> (f64, f64, f64, f64) {
    let phase_x = lane_phase(seed, "1");
    let phase_y = lane_phase(seed, "2");
    let phase_r = lane_phase(seed, "3");
    if style == "papier_mache" {
        // Integer/sub-step quantization is deliberate: every 15 Hz pose is
        // held as an identical two-frame stop-motion exposure.
        let x = (1.25 * (time_seconds * 0.83 + phase_x).sin() * 100.0).round() / 100.0;
        let y = (0.85 * (time_seconds * 1.07 + phase_y).sin() - 0.65 * intensity) * 100.0;
        let y = (y.round()) / 100.0;
        let angle = (0.24 * (time_seconds * 0.71 + phase_r).sin() * 1000.0).round() / 1000.0;
        let scale =
            (1.0 + 0.0025 * (time_seconds * 0.59 + phase_x).sin()) * 100000.0;
        let scale = scale.round() / 100000.0;
        return (x, y, angle, scale);
    }
    let x = 0.92 * (time_seconds * 0.79 + phase_x).sin();
    let y = 0.62 * (time_seconds * 1.01 + phase_y).sin() - 0.42 * intensity;
    let angle = 0.16 * (time_seconds * 0.67 + phase_r).sin();
    let scale = 1.0 + 0.0018 * (time_seconds * 0.53 + phase_x).sin();
    (x, y, angle, scale)
}

/// Adapt normalized engine head controls to the registered 2.5D card.
pub fn smooth_head_motion(
    controls: &HeadControls,
) -> Result<(f64, f64, f64, f64), PortraitSequenceError> {
    let yaw = clamp_finite(controls.yaw, -1.0, 1.0)?;
    let pitch = clamp_finite(controls.pitch, -1.0, 1.0)?;
    let roll = clamp_finite(controls.roll, -1.0, 1.0)?;
    let settle = clamp_finite(controls.settle, 0.0, 1.0)?;
    Ok((
        yaw * 5.75,
        pitch * 5.60,
        roll * 2.30,
        1.0 + (settle - 0.5) * 0.0036,
    ))
}

fn transform_portrait(
    portrait: &RgbaImage,
    translate_x: f64,
    translate_y: f64,
    angle_degrees: f64,
    scale: f64,
) -> RgbaImage {
    let center = f64::from(RIG_SIZE - 1) / 2.0;
    let angle = angle_degrees * std::f64::consts::PI / 180.0;
    let cosine = angle.cos() / scale;
    let sine = angle.sin() / scale;
    // The warp expects the inverse transform from output coordinates to source.
    let a = cosine;
    let b = sine;
    let d = -sine;
    let e = cosine;
    let c = center - a * (center + translate_x) - b * (center + translate_y);
    let f = center - d * (center + translate_x) - e * (center + translate_y);
    warp_affine(portrait, [a, b, c, d, e, f])
}

fn frame_filename(frame_index: u32) -> String {
    format!("frame_{:06}.png", frame_index + 1)
}

fn atomic_save_png(image: &RgbaImage, path: &Path) -> Result<(), PortraitSequenceError> {
    let temporary = path.with_file_name(format!(".{}.tmp", file_name(path)));
    let mut bytes = Vec::new();
    {
        use image::ImageEncoder;
        image::codecs::png::PngEncoder::new(std::io::Cursor::new(&mut bytes)).write_image(
            image.as_raw(),
            image.width(),
            image.height(),
            image::ExtendedColorType::Rgba8,
        )?;
    }
    let mut file = std::fs::File::create(&temporary)?;
    file.write_all(&bytes)?;
    std::fs::rename(&temporary, path)?;
    Ok(())
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn prepare_output(output_dir: &Path, overwrite: bool) -> Result<PathBuf, PortraitSequenceError> {
    let resolved = output_dir.canonicalize().unwrap_or_else(|_| output_dir.to_path_buf());
    std::fs::create_dir_all(&resolved)?;
    let mut existing: Vec<PathBuf> = std::fs::read_dir(&resolved)?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .map(|name| {
                    name.len() == 16
                        && name.starts_with("frame_")
                        && name.ends_with(".png")
                        && name[6..12].bytes().all(|byte| byte.is_ascii_digit())
                })
                .unwrap_or(false)
        })
        .collect();
    existing.sort();
    let manifest = resolved.join("sequence.render.json");
    let temporary_manifest = resolved.join(".sequence.render.json.tmp");
    if (!existing.is_empty() || manifest.exists() || temporary_manifest.exists()) && !overwrite {
        return invalid(format!(
            "Output sequence already exists in {}; choose a fresh directory or pass --overwrite",
            resolved.display()
        ));
    }
    if overwrite {
        for path in existing {
            std::fs::remove_file(path)?;
        }
        for path in [manifest, temporary_manifest] {
            if path.exists() {
                std::fs::remove_file(path)?;
            }
        }
    }
    Ok(resolved)
}

fn sequence_hash(paths: &[PathBuf]) -> Result<String, PortraitSequenceError> {
    let mut hasher = sha2::Sha256::default();
    hasher.update(b"avatar-rgba-png-sequence-v1\0");
    for path in paths {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        hasher.update((name.len() as u32).to_be_bytes());
        hasher.update(name.as_bytes());
        let size = std::fs::metadata(path)?.len();
        hasher.update(size.to_be_bytes());
        let mut file = std::fs::File::open(path)?;
        let mut chunk = vec![0u8; 1024 * 1024];
        loop {
            let read = file.read(&mut chunk)?;
            if read == 0 {
                break;
            }
            hasher.update(&chunk[..read]);
        }
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn write_manifest(path: &Path, payload: &Value) -> Result<(), PortraitSequenceError> {
    let temporary = path.with_file_name(format!(".{}.tmp", file_name(path)));
    std::fs::write(
        &temporary,
        format!("{}\n", serde_json::to_string_pretty(payload).expect("manifest serializes")),
    )?;
    std::fs::rename(&temporary, path)?;
    Ok(())
}

fn is_within(path: &Path, directory: &Path) -> bool {
    path.starts_with(directory)
}

fn validate_character_registration(
    package: &CharacterPackage,
) -> Result<(), PortraitSequenceError> {
    let registration = package.registration();
    let atlas = registration
        .get("atlas")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            PortraitSequenceError::Invalid(
                "Character package has incomplete atlas registration".to_string(),
            )
        })?;
    let portrait = registration
        .get("portrait")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            PortraitSequenceError::Invalid(
                "Character package has incomplete atlas registration".to_string(),
            )
        })?;
    let features = registration
        .get("feature_regions")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            PortraitSequenceError::Invalid(
                "Character package has incomplete atlas registration".to_string(),
            )
        })?;
    let expected: Vec<(&str, Option<Value>, Value)> = vec![
        (
            "atlas.width",
            atlas.get("width").cloned(),
            Value::from(ATLAS_SIZE.0),
        ),
        (
            "atlas.height",
            atlas.get("height").cloned(),
            Value::from(ATLAS_SIZE.1),
        ),
        (
            "atlas.x_edges",
            atlas.get("x_edges").cloned(),
            json!(ATLAS_X_EDGES),
        ),
        (
            "atlas.y_edges",
            atlas.get("y_edges").cloned(),
            json!(ATLAS_Y_EDGES),
        ),
        (
            "portrait.width",
            portrait.get("width").cloned(),
            Value::from(RIG_SIZE),
        ),
        (
            "portrait.height",
            portrait.get("height").cloned(),
            Value::from(RIG_SIZE),
        ),
        (
            "portrait.base_cell",
            portrait.get("base_cell").cloned(),
            Value::from(BASE_CELL as u64),
        ),
        (
            "portrait.blink_cell",
            portrait.get("blink_cell").cloned(),
            Value::from(BLINK_CELL as u64),
        ),
        (
            "portrait.closed_mouth_cell",
            portrait.get("closed_mouth_cell").cloned(),
            Value::from(CLOSED_CELL as u64),
        ),
        (
            "features.mouth.source_box",
            features
                .get("mouth")
                .and_then(Value::as_object)
                .and_then(|mouth| mouth.get("source_box"))
                .cloned(),
            json!([MOUTH_REGION.0, MOUTH_REGION.1, MOUTH_REGION.2, MOUTH_REGION.3]),
        ),
        (
            "features.eyes.source_box",
            features
                .get("eyes")
                .and_then(Value::as_object)
                .and_then(|eyes| eyes.get("source_box"))
                .cloned(),
            json!([EYE_REGION.0, EYE_REGION.1, EYE_REGION.2, EYE_REGION.3]),
        ),
    ];
    let mut mismatches = Vec::new();
    for (name, measured, required) in expected {
        if measured.as_ref() != Some(&required) {
            mismatches.push(name);
        }
    }
    if !mismatches.is_empty() {
        return invalid(format!(
            "Character registration is incompatible with this portrait backend: {}",
            mismatches.join(", ")
        ));
    }
    let viseme_cells = registered_viseme_cells(package)?;
    if viseme_cells["closed"] != CLOSED_CELL {
        return invalid(
            "Character closed viseme cell does not match the registered portrait",
        );
    }
    registered_eye_entries(package)?;
    Ok(())
}

/// One complete sequence render request.
#[derive(Debug, Clone)]
pub struct SequenceRequest {
    pub atlas: PathBuf,
    pub timeline: PathBuf,
    pub style: String,
    pub characters_root: PathBuf,
    pub character: String,
    pub output_dir: PathBuf,
    pub fps: u32,
    pub seed: u64,
    pub frame_limit: Option<usize>,
    pub overwrite: bool,
    pub expected_atlas_sha256: Option<String>,
    pub expected_timeline_sha256: Option<String>,
}

/// Render one deterministic RGBA portrait sequence and write its manifest.
pub fn render_sequence(request: &SequenceRequest) -> Result<Value, PortraitSequenceError> {
    if request.fps != FPS {
        return invalid(format!(
            "This registered proof contract requires exactly {FPS} fps"
        ));
    }
    if let Some(frame_limit) = request.frame_limit
        && frame_limit == 0 {
            return invalid("--frame-limit must be positive");
        }

    let package = avatar_core::load_character_package(&request.characters_root, &request.character)
        .map_err(|error| {
            PortraitSequenceError::Invalid(format!(
                "Cannot load character package {:?}: {error}",
                request.character
            ))
        })?;
    validate_character_registration(&package)?;

    let atlas_snapshot = input_snapshot(&request.atlas)?;
    let timeline_snapshot = input_snapshot(&request.timeline)?;
    if let Some(expected) = &request.expected_atlas_sha256 {
        let expected = expected.to_lowercase();
        if atlas_snapshot.sha256 != expected {
            return invalid(format!(
                "Registered atlas hash mismatch: expected {expected}, measured {}",
                atlas_snapshot.sha256
            ));
        }
    }
    if let Some(expected) = &request.expected_timeline_sha256 {
        let expected = expected.to_lowercase();
        if timeline_snapshot.sha256 != expected {
            return invalid(format!(
                "Control timeline file hash mismatch: expected {expected}, measured {}",
                timeline_snapshot.sha256
            ));
        }
    }

    // Perform all source/output topology checks before creating, overwriting,
    // or unlinking any derived file. `--overwrite` can therefore never clean
    // a source directory, even if it is passed accidentally as the destination.
    let output_candidate = request.output_dir.canonicalize().unwrap_or_else(|_| request.output_dir.clone());
    if is_within(&output_candidate, atlas_snapshot.path.parent().unwrap_or(Path::new("/")))
        || is_within(&atlas_snapshot.path, &output_candidate)
    {
        return invalid(
            "Output directory must remain isolated from the expression atlas directory",
        );
    }
    if is_within(&output_candidate, timeline_snapshot.path.parent().unwrap_or(Path::new("/")))
        || is_within(&timeline_snapshot.path, &output_candidate)
    {
        return invalid(
            "Output directory must remain isolated from the control timeline file",
        );
    }
    let output_dir = prepare_output(&output_candidate, request.overwrite)?;

    let (timeline, events, control_mismatches) = load_timeline(&timeline_snapshot.path)?;
    let duration = timeline["duration"].as_f64().expect("validated above");
    let animation_hz = timeline.get("animation_hz").and_then(Value::as_f64).unwrap_or(PAPIER_CONTROL_HZ);
    if request.style == "papier_mache" && !is_close(animation_hz, PAPIER_CONTROL_HZ, 1.0e-9) {
        return invalid(format!(
            "Papier-mache requires a {PAPIER_CONTROL_HZ} Hz timeline; received {animation_hz} Hz"
        ));
    }

    let cells = load_registered_cells(&atlas_snapshot.path)?;
    let mouth_mask = local_mask(
        &soft_rounded_mask(MOUTH_MASK_BOX, 74.0, 18.0),
        MOUTH_REGION,
    );
    let eye_mask = local_mask(&soft_rounded_mask(EYE_MASK_BOX, 72.0, 22.0), EYE_REGION);
    let paper = if request.style == "papier_mache" {
        Some(paper_texture(RIG_SIZE, request.seed))
    } else {
        None
    };
    let viseme_cells = registered_viseme_cells(&package)?;
    let blink_times: Vec<f64> = timeline
        .get("blink_times")
        .and_then(Value::as_array)
        .map(|values| values.iter().filter_map(Value::as_f64).collect())
        .unwrap_or_default();
    if blink_times
        .iter()
        .any(|value| !value.is_finite() || *value < 0.0 || *value > duration)
    {
        return invalid("Control timeline contains an invalid blink time");
    }
    let papier_blink_ticks: std::collections::HashSet<i64> = blink_times
        .iter()
        .map(|value| (value * PAPIER_CONTROL_HZ).round() as i64)
        .collect();

    let animation_engine = if request.style == "smooth" {
        Some(
            AnimationEngine::new(package.clone(), timeline.clone(), Some(request.seed), None)
                .map_err(|error| PortraitSequenceError::Invalid(error.0))?,
        )
    } else {
        None
    };
    let animation_frames = match &animation_engine {
        Some(engine) => engine
            .sample_frames(FPS)
            .map_err(|error| PortraitSequenceError::Invalid(error.0))?,
        None => Vec::new(),
    };

    let nominal_frame_count = (duration * f64::from(FPS)).ceil() as usize;
    let frame_count = request
        .frame_limit
        .unwrap_or(nominal_frame_count)
        .min(nominal_frame_count);
    let mut frame_records: Vec<Value> = Vec::with_capacity(frame_count);
    let mut frame_paths: Vec<PathBuf> = Vec::with_capacity(frame_count);
    let mut applied_control_records: Vec<Value> = Vec::new();

    for (frame_index, animation_frame_at_index) in (0..frame_count).map(|index| {
        (
            index,
            animation_frames.get(index),
        )
    }) {
        let presentation_time = frame_index as f64 / f64::from(FPS);
        let animation_frame = if request.style == "papier_mache" {
            let tick = (frame_index / PAPIER_HOLD_FRAMES as usize) as i64;
            let event = &events[(tick as usize).min(events.len() - 1)];
            let mouth_patch = event_mouth_patch(&cells, event, &viseme_cells)?;
            let blink = if papier_blink_ticks.contains(&tick) { 1.0 } else { 0.0 };
            let motion_time = tick as f64 / PAPIER_CONTROL_HZ;
            let intensity = event.intensity;
            let portrait = compose_portrait(
                &cells,
                &mouth_patch,
                &mouth_mask,
                &eye_mask,
                blink,
                None,
                None,
            )?;
            (portrait, None, motion_time, intensity)
        } else {
            let animation_frame = animation_frame_at_index.expect("smooth frames cover the render");
            let mouth_patch = animation_mouth_patch(&cells, animation_frame, &package)?;
            let blink = animation_frame.eyes.left_blink.max(animation_frame.eyes.right_blink);
            let portrait = compose_portrait(
                &cells,
                &mouth_patch,
                &mouth_mask,
                &eye_mask,
                blink,
                Some(&package),
                Some(&animation_frame.eyes),
            )?;
            (portrait, Some(animation_frame), presentation_time, animation_frame.speech_intensity)
        };
        let (mut portrait, animation_frame, motion_time, intensity) = animation_frame;
        if let Some(paper) = &paper {
            portrait = apply_paper_surface(&portrait, paper);
        }
        let (translate_x, translate_y, angle, scale) = match &animation_frame {
            None => motion(&request.style, motion_time, intensity, request.seed),
            Some(frame) => smooth_head_motion(&frame.head)?,
        };
        portrait = transform_portrait(&portrait, translate_x, translate_y, angle, scale);

        let frame_path = output_dir.join(frame_filename(frame_index as u32));
        atomic_save_png(&portrait, &frame_path)?;
        let frame_hash = sha256_file(&frame_path)?;
        frame_paths.push(frame_path.clone());
        let mut frame_record = Map::new();
        frame_record.insert("index".into(), (frame_index as u64).into());
        frame_record.insert(
            "name".into(),
            frame_path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
                .into(),
        );
        frame_record.insert(
            "presentation_time".into(),
            round(presentation_time, 9).into(),
        );
        frame_record.insert("sha256".into(), frame_hash.into());
        frame_record.insert(
            "bytes".into(),
            std::fs::metadata(&frame_path)?.len().into(),
        );
        if let Some(frame) = animation_frame {
            let mut viseme_controls = Map::new();
            viseme_controls.insert("primary".into(), frame.primary_viseme.into());
            viseme_controls.insert("secondary".into(), frame.secondary_viseme.into());
            viseme_controls.insert("mix".into(), round(frame.viseme_mix, 8).into());
            viseme_controls.insert(
                "speech_intensity".into(),
                round(frame.speech_intensity, 8).into(),
            );
            let mut mouth_controls = Map::new();
            for (name, value) in frame.mouth.fields() {
                mouth_controls.insert(name.to_string(), round(value, 8).into());
            }
            let mut eye_controls = Map::new();
            for (name, value) in [
                ("left_gaze_x", frame.eyes.left_gaze_x),
                ("left_gaze_y", frame.eyes.left_gaze_y),
                ("right_gaze_x", frame.eyes.right_gaze_x),
                ("right_gaze_y", frame.eyes.right_gaze_y),
                ("left_blink", frame.eyes.left_blink),
                ("right_blink", frame.eyes.right_blink),
                ("left_lid_follow", frame.eyes.left_lid_follow),
                ("right_lid_follow", frame.eyes.right_lid_follow),
            ] {
                eye_controls.insert(name.to_string(), round(value, 8).into());
            }
            eye_controls.insert("fixation_id".into(), frame.eyes.fixation_id.clone().into());
            let mut head_controls = Map::new();
            for (name, value) in frame.head.fields() {
                head_controls.insert(name.to_string(), round(value, 8).into());
            }
            frame_record.insert("viseme_controls".into(), Value::Object(viseme_controls));
            frame_record.insert("mouth_controls".into(), Value::Object(mouth_controls));
            frame_record.insert("eye_controls".into(), Value::Object(eye_controls));
            frame_record.insert("head_controls".into(), Value::Object(head_controls));

            let mut applied = Map::new();
            applied.insert("viseme_controls".into(), frame_record["viseme_controls"].clone());
            applied.insert("mouth_controls".into(), frame_record["mouth_controls"].clone());
            applied.insert("eye_controls".into(), frame_record["eye_controls"].clone());
            applied.insert("head_controls".into(), frame_record["head_controls"].clone());
            applied_control_records.push(Value::Object(applied));
        }
        frame_records.push(Value::Object(frame_record));
    }

    verify_unchanged(&atlas_snapshot, "Expression atlas")?;
    verify_unchanged(&timeline_snapshot, "Control timeline")?;
    let sequence_sha = sequence_hash(&frame_paths)?;
    let semantic_control_hash = canonical_payload_sha256(&timeline, Some("control_timeline_sha256"));
    let mut viseme_to_cell = Map::new();
    for (name, cell) in &viseme_cells {
        viseme_to_cell.insert(name.clone(), (*cell as u64).into());
    }

    let mut manifest = Map::new();
    manifest.insert("schema_version".into(), 1.into());
    manifest.insert("renderer_version".into(), RENDERER_VERSION.into());
    manifest.insert("style".into(), request.style.clone().into());
    manifest.insert(
        "character".into(),
        json!({
            "id": package.character_id(),
            "package_sha256": package.package_hash(),
            "private_sources_embedded": false,
        }),
    );
    manifest.insert(
        "inputs".into(),
        json!({
            "expression_atlas": {
                "sha256": atlas_snapshot.sha256,
                "bytes": atlas_snapshot.bytes,
                "embedded_or_copied": false,
            },
            "control_timeline": {
                "file_sha256": timeline_snapshot.sha256,
                "semantic_sha256": semantic_control_hash,
                "declared_semantic_sha256": timeline.get("control_timeline_sha256").cloned().unwrap_or(Value::Null),
                "audio_sha256": timeline.get("audio_sha256").cloned().unwrap_or(Value::Null),
                "bytes": timeline_snapshot.bytes,
                "embedded_or_copied": false,
            },
            "immutability_verified_after_render": true,
        }),
    );
    manifest.insert(
        "atlas_registration".into(),
        json!({
            "width": ATLAS_SIZE.0,
            "height": ATLAS_SIZE.1,
            "x_edges": ATLAS_X_EDGES,
            "y_edges": ATLAS_Y_EDGES,
            "base_cell": BASE_CELL,
            "blink_cell": BLINK_CELL,
            "viseme_to_cell": Value::Object(viseme_to_cell),
            "identity_policy": "neutral base plus localized mouth, iris, and eyelid crops",
            "full_tile_crossfades": false,
        }),
    );
    manifest.insert(
        "control_normalization".into(),
        json!({
            "categorical_viseme_authoritative": true,
            "ignored_fields": ["mouth_round", "mouth_wide"],
            "declared_cell_mismatch_count": control_mismatches["declared_cell"],
            "ignored_legacy_continuous_mismatch_count": control_mismatches["ignored_legacy_continuous"],
        }),
    );
    manifest.insert(
        "sequence".into(),
        json!({
            "format": "PNG",
            "pixel_mode": "RGBA",
            "width": RIG_SIZE,
            "height": RIG_SIZE,
            "fps": FPS,
            "frame_count": frame_count,
            "nominal_full_frame_count": nominal_frame_count,
            "partial": frame_count != nominal_frame_count,
            "duration_seconds": round(frame_count as f64 / f64::from(FPS), 9),
            "source_duration_seconds": round(duration, 9),
            "sequence_sha256": sequence_sha,
            "sequence_hash_algorithm": "sha256(avatar-rgba-png-sequence-v1\\0 + repeated u32be(name_bytes) + name + u64be(file_bytes) + exact_png_bytes)",
        }),
    );
    manifest.insert(
        "motion".into(),
        json!({
            "seed": request.seed,
            "control_hz": if request.style == "papier_mache" { PAPIER_CONTROL_HZ } else { f64::from(FPS) },
            "hold_frames": if request.style == "papier_mache" { PAPIER_HOLD_FRAMES } else { 1 },
            "mouth_transition": if request.style == "papier_mache" { "categorical_two_frame_hold" } else { "localized_smoothstep" },
            "blink_transition": if request.style == "papier_mache" { "discrete_full_closure" } else { "independent_asymmetric_smootherstep_with_lid_follow" },
            "gaze_transition": if request.style == "papier_mache" { "none" } else { "bounded_fixations_micro_saccades_and_drift" },
            "animation_controls_sha256": match &animation_engine {
                None => Value::Null,
                Some(_) => AnimationEngine::controls_sha256(&animation_frames[..frame_count]).into(),
            },
            "applied_controls_sha256": if animation_engine.is_none() {
                Value::Null
            } else {
                canonical_payload_sha256(
                    &json!({ "frames": applied_control_records }),
                    None,
                )
                .into()
            },
            "smooth_backend_adapter": if animation_engine.is_none() {
                Value::Null
            } else {
                SMOOTH_ADAPTER_VERSION.into()
            },
            "smooth_channels_applied": if animation_engine.is_none() {
                Value::Null
            } else {
                json!({
                    "viseme": ["primary", "secondary", "mix", "speech_intensity"],
                    "mouth": MouthControls::default_fields(),
                    "eyes": [
                        "left_gaze_x", "left_gaze_y", "right_gaze_x", "right_gaze_y",
                        "left_blink", "right_blink", "left_lid_follow", "right_lid_follow",
                    ],
                    "head": HeadControls::default_fields(),
                })
            },
            "paper_texture_fixed_in_portrait_space": request.style == "papier_mache",
        }),
    );
    manifest.insert(
        "runtime".into(),
        json!({
            "implementation": "rust",
            "avatar_pipeline": env!("CARGO_PKG_VERSION"),
        }),
    );
    manifest.insert("frames".into(), Value::Array(frame_records));

    let manifest_path = output_dir.join("sequence.render.json");
    write_manifest(&manifest_path, &Value::Object(manifest.clone()))?;
    Ok(Value::Object(manifest))
}

fn round(value: f64, digits: u32) -> f64 {
    let factor = 10_f64.powi(digits as i32);
    (value * factor).round() / factor
}

/// Helper for serializing control field name lists.
pub trait FieldNames {
    fn default_fields() -> Vec<String>;
}

impl FieldNames for MouthControls {
    fn default_fields() -> Vec<String> {
        MOUTH_CONTROL_NAMES.iter().map(|name| name.to_string()).collect()
    }
}

impl FieldNames for HeadControls {
    fn default_fields() -> Vec<String> {
        ["yaw", "pitch", "roll", "settle"]
            .iter()
            .map(|name| name.to_string())
            .collect()
    }
}

const MOUTH_CONTROL_NAMES: [&str; 8] = [
    "jaw_open",
    "lip_close",
    "lip_round",
    "lip_wide",
    "upper_lip_raise",
    "lower_lip_depress",
    "teeth_show",
    "tongue_show",
];
