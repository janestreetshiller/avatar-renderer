//! Export deterministic backend-neutral controls for one character package.
//!
//! One narration timeline becomes one immutable control document: every frame
//! sampled from absolute audio-clock time, bound to the character package and
//! the source timeline by canonical hashes.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use avatar_core::{
    canonical::canonical_sha256_without_key,
    hash::sha256_file,
    AnimationEngine, ENGINE_VERSION,
};

/// Errors raised while exporting a control document.
#[derive(Debug)]
pub enum ControlsError {
    Io(std::io::Error),
    Engine(avatar_core::AnimationEngineError),
    Invalid(String),
}

impl std::fmt::Display for ControlsError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ControlsError::Io(error) => write!(formatter, "{error}"),
            ControlsError::Engine(error) => write!(formatter, "{error}"),
            ControlsError::Invalid(message) => write!(formatter, "{message}"),
        }
    }
}

impl std::error::Error for ControlsError {}

impl From<std::io::Error> for ControlsError {
    fn from(error: std::io::Error) -> Self {
        ControlsError::Io(error)
    }
}

fn is_within(path: &Path, directory: &Path) -> bool {
    path.starts_with(directory)
}

fn write_json_atomic(path: &Path, payload: &Value) -> Result<(), ControlsError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temporary = path.with_file_name(format!(".{}.tmp", file_name(path)));
    std::fs::write(&temporary, format!("{}\n", serde_json::to_string_pretty(payload).expect("controls serialize")))?;
    std::fs::rename(&temporary, path)?;
    Ok(())
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Arguments for one control export.
#[derive(Debug, Clone)]
pub struct ControlsRequest {
    pub characters_root: PathBuf,
    pub character: String,
    pub timeline: PathBuf,
    pub output: PathBuf,
    pub fps: u32,
    pub seed: Option<u64>,
    pub expected_audio_sha256: Option<String>,
}

/// Build the control document and write it atomically.
pub fn build(request: &ControlsRequest) -> Result<Value, ControlsError> {
    let timeline_path = request
        .timeline
        .canonicalize()
        .map_err(|error| ControlsError::Io(error))?;
    let output = request
        .output
        .canonicalize()
        .unwrap_or_else(|_| request.output.clone());
    if is_within(&output, timeline_path.parent().unwrap_or(Path::new("/"))) {
        return Err(ControlsError::Invalid(
            "output must remain isolated from the private control timeline".to_string(),
        ));
    }
    let package = avatar_core::load_character_package(&request.characters_root, &request.character)
        .map_err(|error| ControlsError::Invalid(error.to_string()))?;
    let timeline = avatar_core::load_timeline(&timeline_path).map_err(ControlsError::Engine)?;
    let engine = AnimationEngine::new(
        package.clone(),
        timeline.clone(),
        request.seed,
        request.expected_audio_sha256.as_deref(),
    )
    .map_err(ControlsError::Engine)?;
    let frames = engine.sample_frames(request.fps).map_err(ControlsError::Engine)?;

    let mut controls_frames = Vec::with_capacity(frames.len());
    for frame in &frames {
        controls_frames.push(frame.to_value());
    }

    let mut character = Map::new();
    character.insert("id".into(), package.character_id().into());
    character.insert("package_sha256".into(), package.package_hash().into());
    let mut source_timeline = Map::new();
    source_timeline.insert("file_sha256".into(), sha256_file(&timeline_path)?.into());
    source_timeline.insert(
        "semantic_sha256".into(),
        engine.semantic_timeline_sha256().into(),
    );
    source_timeline.insert(
        "audio_sha256".into(),
        timeline
            .get("audio_sha256")
            .cloned()
            .unwrap_or(Value::Null),
    );
    source_timeline.insert("embedded_or_copied".into(), false.into());
    let mut timing = Map::new();
    timing.insert("fps".into(), request.fps.into());
    timing.insert("duration_seconds".into(), engine.duration().into());
    timing.insert("frame_count".into(), frames.len().into());

    let mut payload = Map::new();
    payload.insert("schema_version".into(), 1.into());
    payload.insert("engine_version".into(), ENGINE_VERSION.into());
    payload.insert("character".into(), Value::Object(character));
    payload.insert("source_timeline".into(), Value::Object(source_timeline));
    payload.insert("timing".into(), Value::Object(timing));
    payload.insert("seed".into(), engine.seed().into());
    payload.insert(
        "controls_sha256".into(),
        AnimationEngine::controls_sha256(&frames).into(),
    );
    payload.insert("frames".into(), Value::Array(controls_frames));

    let document = Value::Object(payload);
    write_json_atomic(&request.output, &document)?;
    Ok(document)
}

/// Short machine-readable summary of one export.
pub fn summary(document: &Value) -> Value {
    let mut summary = Map::new();
    summary.insert(
        "character".into(),
        document["character"]["id"].clone(),
    );
    summary.insert(
        "frame_count".into(),
        document["timing"]["frame_count"].clone(),
    );
    summary.insert(
        "engine_version".into(),
        document["engine_version"].clone(),
    );
    Value::Object(summary)
}

/// Hex SHA-256 of the canonical form of a control document minus its own
/// controls hash, used when a manifest binds control content.
pub fn semantic_controls_sha256(document: &Value) -> String {
    canonical_sha256_without_key(document, "controls_sha256")
}
