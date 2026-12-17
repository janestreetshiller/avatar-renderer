//! Validate and package cryptographically bound dual-style proof media.
//!
//! The proof manifest is intentionally separate from the private asset
//! manifest. Private source paths never need to enter a tracked render-job or
//! proof file. Encoding uses the host's `ffmpeg`; probing uses `ffprobe`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Map, Value};

use avatar_core::hash::sha256_file;

use crate::asset_guard::validate_private_assets;

pub const REQUIRED_STYLES: [&str; 2] = ["papier_mache", "smooth"];
pub const AUDIO_ASSET_ROLES: [&str; 3] = ["audio", "audio_clock", "narration"];
pub const DEFAULT_AV_START_TOLERANCE_SECONDS: f64 = 0.010;

/// Errors raised when a proof contract cannot be interpreted safely.
#[derive(Debug)]
pub enum ProofManifestError {
    Invalid(String),
    Io(std::io::Error),
}

impl std::fmt::Display for ProofManifestError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProofManifestError::Invalid(message) => write!(formatter, "{message}"),
            ProofManifestError::Io(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for ProofManifestError {}

impl From<std::io::Error> for ProofManifestError {
    fn from(error: std::io::Error) -> Self {
        ProofManifestError::Io(error)
    }
}

impl From<image::ImageError> for ProofManifestError {
    fn from(error: image::ImageError) -> Self {
        ProofManifestError::Invalid(error.to_string())
    }
}

fn invalid<T>(message: impl Into<String>) -> Result<T, ProofManifestError> {
    Err(ProofManifestError::Invalid(message.into()))
}

fn require_binary(name: &str) -> Result<String, ProofManifestError> {
    for directory in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        let candidate = directory.join(name);
        if candidate.is_file() {
            return Ok(candidate.to_string_lossy().into_owned());
        }
    }
    invalid(format!("Required executable not found: {name}"))
}

fn run(command: &mut Command, binary: bool) -> Result<Vec<u8>, ProofManifestError> {
    let output = command.output()?;
    if !output.status.success() {
        return invalid(format!(
            "Command failed ({}): {}",
            command.get_program().to_string_lossy(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(if binary { output.stdout } else { output.stdout })
}

fn rate(value: Option<&Value>) -> Result<f64, ProofManifestError> {
    let Some(value) = value else {
        return invalid("Invalid frame rate");
    };
    let result = if let Some(text) = value.as_str() {
        if let Some((numerator, denominator)) = text.split_once('/') {
            numerator.parse::<f64>().ok().zip(denominator.parse::<f64>().ok()).map(|(a, b)| a / b)
        } else {
            text.parse::<f64>().ok()
        }
    } else {
        value.as_f64()
    };
    let Some(result) = result else {
        return invalid(format!("Invalid frame rate: {value:?}"));
    };
    if !result.is_finite() || result <= 0.0 {
        return invalid(format!("Invalid frame rate: {value:?}"));
    }
    Ok(result)
}

fn stream_duration(stream: &Value, format_details: &Value) -> Result<f64, ProofManifestError> {
    let value = stream
        .get("duration")
        .or_else(|| format_details.get("duration"))
        .cloned()
        .unwrap_or(json!(0.0));
    let result = value
        .as_f64()
        .or_else(|| value.as_str().and_then(|text| text.parse().ok()));
    let Some(result) = result else {
        return invalid(format!("Invalid media duration: {value:?}"));
    };
    if !result.is_finite() || result < 0.0 {
        return invalid(format!("Invalid media duration: {value:?}"));
    }
    Ok(result)
}

fn probe(path: &Path) -> Result<Value, ProofManifestError> {
    let output = run(
        Command::new(require_binary("ffprobe")?)
            .args([
                "-v",
                "error",
                "-count_frames",
                "-show_entries",
                "stream=codec_type,codec_name,width,height,avg_frame_rate,start_time,duration,nb_read_frames,nb_frames,sample_rate,channels",
                "-show_entries",
                "format=duration",
                "-of",
                "json",
            ])
            .arg(path),
        false,
    )?;
    let parsed: Value = serde_json::from_slice(&output).map_err(|error| {
        ProofManifestError::Invalid(format!(
            "ffprobe returned invalid JSON for {}: {error}",
            path.display()
        ))
    })?;
    Ok(parsed)
}

fn packet_hash(path: &Path) -> Result<String, ProofManifestError> {
    let output = run(
        Command::new(require_binary("ffmpeg")?)
            .args(["-v", "error", "-i"])
            .arg(path)
            .args(["-map", "0:a:0", "-c", "copy", "-f", "hash", "-hash", "sha256", "-"]),
        false,
    )?;
    let text = String::from_utf8_lossy(&output);
    let Some((_, value)) = text.trim().split_once('=') else {
        return invalid(format!(
            "Unable to parse encoded audio hash for {}: {text:?}",
            path.display()
        ));
    };
    let result = value.trim().to_lowercase();
    if result.len() != 64 || !result.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()) {
        return invalid(format!(
            "Invalid encoded audio hash for {}: {result:?}",
            path.display()
        ));
    }
    Ok(result)
}

fn decoded_pcm(
    path: &Path,
    sample_rate: u32,
    channels: u32,
) -> Result<(String, u64), ProofManifestError> {
    use sha2::Digest;
    let output = run(
        Command::new(require_binary("ffmpeg")?)
            .args(["-v", "error", "-i"])
            .arg(path)
            .args([
                "-map",
                "0:a:0",
                "-ac",
                &channels.to_string(),
                "-ar",
                &sample_rate.to_string(),
                "-c:a",
                "pcm_s16le",
                "-f",
                "s16le",
                "-",
            ]),
        true,
    )?;
    let frame_bytes = channels * 2;
    if output.len() % frame_bytes as usize != 0 {
        return invalid(format!("Decoded PCM is not frame-aligned for {}", path.display()));
    }
    let mut hasher = sha2::Sha256::default();
    hasher.update(&output);
    Ok((format!("{:x}", hasher.finalize()), (output.len() / frame_bytes as usize) as u64))
}

fn black_frames(path: &Path) -> Result<u64, ProofManifestError> {
    let output = Command::new(require_binary("ffmpeg")?)
        .args(["-v", "info", "-i"])
        .arg(path)
        .args([
            "-map",
            "0:v:0",
            "-vf",
            "blackframe=amount=98:threshold=32",
            "-an",
            "-f",
            "null",
            "-",
        ])
        .stderr(std::process::Stdio::piped())
        .output()?;
    if !output.status.success() {
        return invalid(format!(
            "Black-frame scan failed for {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut frames = BTreeSet::new();
    for line in stderr.lines() {
        if !line.contains("blackframe") {
            continue;
        }
        if let Some(index) = line.split("frame:").nth(1) {
            let digits: String = index
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            if let Ok(frame) = digits.parse::<u64>() {
                frames.insert(frame);
            }
        }
    }
    Ok(frames.len() as u64)
}

/// Collect normalized media evidence with ffprobe and ffmpeg.
pub fn collect_media_evidence(
    path: &Path,
    pcm_sample_rate: Option<u32>,
    pcm_channels: Option<u32>,
    require_video: bool,
) -> Result<Value, ProofManifestError> {
    let details = probe(path)?;
    let streams = details.get("streams").and_then(Value::as_array).cloned().unwrap_or_default();
    let audio_streams: Vec<&Value> = streams
        .iter()
        .filter(|stream| stream.get("codec_type").and_then(Value::as_str) == Some("audio"))
        .collect();
    let video_streams: Vec<&Value> = streams
        .iter()
        .filter(|stream| stream.get("codec_type").and_then(Value::as_str) == Some("video"))
        .collect();
    if audio_streams.len() != 1 {
        return invalid(format!(
            "Expected exactly one audio stream in {}; found {}",
            path.display(),
            audio_streams.len()
        ));
    }
    if require_video && video_streams.len() != 1 {
        return invalid(format!(
            "Expected exactly one video stream in {}; found {}",
            path.display(),
            video_streams.len()
        ));
    }
    let audio = audio_streams[0];
    let native_rate = audio.get("sample_rate").and_then(Value::as_u64).unwrap_or(0) as u32;
    let native_channels = audio.get("channels").and_then(Value::as_u64).unwrap_or(0) as u32;
    if native_rate == 0 || native_channels == 0 {
        return invalid(format!("Invalid audio layout in {}", path.display()));
    }
    let decode_rate = pcm_sample_rate.unwrap_or(native_rate);
    let decode_channels = pcm_channels.unwrap_or(native_channels);
    let (pcm_hash, pcm_frames) = decoded_pcm(path, decode_rate, decode_channels)?;
    let mut result = Map::new();
    result.insert("audio_stream_count".into(), audio_streams.len().into());
    result.insert("video_stream_count".into(), video_streams.len().into());
    result.insert(
        "audio".into(),
        json!({
            "codec": audio.get("codec_name").cloned().unwrap_or(Value::Null),
            "sample_rate": native_rate,
            "channels": native_channels,
            "start": audio.get("start_time").and_then(Value::as_f64).unwrap_or(0.0),
            "duration": stream_duration(audio, details.get("format").unwrap_or(&Value::Null))?,
        }),
    );
    result.insert("packet_sha256".into(), packet_hash(path)?.into());
    result.insert("decoded_pcm_sha256".into(), pcm_hash.into());
    result.insert("decoded_pcm_frames".into(), pcm_frames.into());
    result.insert("decoded_pcm_sample_rate".into(), decode_rate.into());
    result.insert("decoded_pcm_channels".into(), decode_channels.into());
    if require_video {
        let video = video_streams[0];
        let frame_value = video
            .get("nb_read_frames")
            .or_else(|| video.get("nb_frames"))
            .cloned();
        if frame_value.is_none() || frame_value.as_ref() == Some(&json!("N/A")) {
            return invalid(format!("No decoded frame count reported for {}", path.display()));
        }
        result.insert(
            "video".into(),
            json!({
                "codec": video.get("codec_name").cloned().unwrap_or(Value::Null),
                "width": video.get("width").and_then(Value::as_u64).unwrap_or(0),
                "height": video.get("height").and_then(Value::as_u64).unwrap_or(0),
                "fps": rate(video.get("avg_frame_rate"))?,
                "frame_count": frame_value
                    .and_then(|value| value.as_str().and_then(|text| text.parse::<u64>().ok()).or(value.as_u64()))
                    .unwrap_or(0),
                "start": video.get("start_time").and_then(Value::as_f64).unwrap_or(0.0),
                "duration": stream_duration(video, details.get("format").unwrap_or(&Value::Null))?,
            }),
        );
        result.insert("black_frames".into(), black_frames(path)?.into());
    }
    Ok(Value::Object(result))
}

fn add_check(checks: &mut Vec<Value>, name: &str, passed: bool, measured: Value, expected: String) {
    checks.push(json!({
        "name": name,
        "passed": passed,
        "measured": measured,
        "expected": expected,
    }));
}

fn load_json(path: &Path, description: &str) -> Result<Value, ProofManifestError> {
    let text = std::fs::read_to_string(path).map_err(|error| ProofManifestError::Io(error))?;
    let payload: Value = serde_json::from_str(&text).map_err(|error| {
        ProofManifestError::Invalid(format!(
            "Cannot read {description} {}: {error}",
            path.display()
        ))
    })?;
    if !payload.is_object() {
        return invalid(format!("{description} root must be a JSON object"));
    }
    Ok(payload)
}

fn resolve(base: &Path, value: Option<&Value>, description: &str) -> Result<PathBuf, ProofManifestError> {
    let Some(value) = value.and_then(Value::as_str).filter(|value| !value.is_empty()) else {
        return invalid(format!("{description} must be a non-empty path string"));
    };
    let path = Path::new(value);
    if path.is_absolute() {
        Ok(path.canonicalize().unwrap_or_else(|_| path.to_path_buf()))
    } else {
        Ok(base.join(path).canonicalize().unwrap_or_else(|_| base.join(path)))
    }
}

fn valid_sha(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_str)
        .map(|text| {
            text.len() == 64
                && text.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        })
        .unwrap_or(false)
}

fn number(value: Option<&Value>) -> Option<f64> {
    let result = value?.as_f64().or_else(|| value?.as_str()?.parse().ok())?;
    result.is_finite().then_some(result)
}

fn integer(value: Option<&Value>) -> Option<i64> {
    let value = number(value)?;
    (value.fract() == 0.0).then_some(value as i64)
}

fn manifest_output_path(
    render_manifest_path: &Path,
    output: Option<&Value>,
) -> Option<PathBuf> {
    let value = output?.get("path")?;
    resolve(render_manifest_path.parent()?, Some(value), "render manifest output.path").ok()
}

/// Validate raw assets, proof media, manifests, and the A/B contract.
pub fn validate_dual_style_proof(
    repo_root: &Path,
    asset_manifest_path: &Path,
    proof_manifest_path: &Path,
) -> Result<Value, ProofManifestError> {
    let repo_root = repo_root.canonicalize()?;
    let proof_manifest_path = proof_manifest_path.canonicalize()?;
    let asset_report = validate_private_assets(&repo_root, asset_manifest_path, None)
        .map_err(|error| ProofManifestError::Invalid(error.to_string()))?;
    let asset_by_id: BTreeMap<String, &Value> = asset_report["assets"]
        .as_array()
        .map(|assets| {
            assets
                .iter()
                .filter_map(|asset| {
                    asset["id"].as_str().map(|id| (id.to_string(), asset))
                })
                .collect()
        })
        .unwrap_or_default();
    let proof_manifest = load_json(&proof_manifest_path, "proof manifest")?;
    if proof_manifest["schema_version"] != 1 {
        return invalid("Proof manifest schema_version must be 1");
    }
    let mut checks: Vec<Value> = Vec::new();
    add_check(
        &mut checks,
        "private assets: guard passed",
        asset_report["passed"].as_bool().unwrap_or(false),
        asset_report["passed"].clone(),
        "true".to_string(),
    );

    let control = proof_manifest
        .get("control")
        .and_then(Value::as_object)
        .ok_or_else(|| ProofManifestError::Invalid("Proof manifest control must be an object".to_string()))?;
    let control_path = resolve(
        proof_manifest_path.parent().expect("proof manifest has a parent"),
        control.get("path"),
        "control.path",
    )?;
    if !control_path.is_file() {
        return invalid(format!("Control file does not exist: {}", control_path.display()));
    }
    let actual_control_hash = sha256_file(&control_path)?;
    add_check(
        &mut checks,
        "control: raw file binding",
        valid_sha(control.get("sha256")) && control["sha256"].as_str() == Some(&actual_control_hash),
        json!({"declared": control.get("sha256").cloned().unwrap_or(Value::Null), "actual": actual_control_hash}),
        "declared SHA-256 equals actual control bytes".to_string(),
    );

    let proofs = proof_manifest
        .get("proofs")
        .and_then(Value::as_array)
        .filter(|proofs| proofs.len() == 2)
        .ok_or_else(|| {
            ProofManifestError::Invalid("Proof manifest must contain exactly two proofs".to_string())
        })?;

    let mut normalized: Vec<Value> = Vec::with_capacity(proofs.len());
    let mut source_evidence_cache: BTreeMap<String, Value> = BTreeMap::new();
    for (index, entry) in proofs.iter().enumerate() {
        let entry = entry.as_object().ok_or_else(|| {
            ProofManifestError::Invalid(format!("proofs[{index}] must be an object"))
        })?;
        let proof_id = entry.get("id").and_then(Value::as_str);
        let style = entry.get("style").and_then(Value::as_str);
        let label = proof_id.filter(|id| !id.is_empty()).unwrap_or("proofs[index]");
        let media_path = resolve(
            proof_manifest_path.parent().expect("parent"),
            entry.get("media_path"),
            &format!("{label}.media_path"),
        )?;
        let render_manifest_path = resolve(
            proof_manifest_path.parent().expect("parent"),
            entry.get("render_manifest_path"),
            &format!("{label}.render_manifest_path"),
        )?;
        if !media_path.is_file() {
            return invalid(format!("Proof media does not exist: {}", media_path.display()));
        }
        if !render_manifest_path.is_file() {
            return invalid(format!(
                "Render manifest does not exist: {}",
                render_manifest_path.display()
            ));
        }
        let actual_media_hash = sha256_file(&media_path)?;
        let actual_render_manifest_hash = sha256_file(&render_manifest_path)?;
        let render_manifest = load_json(&render_manifest_path, "render manifest")?;
        let expected = entry
            .get("expected_media")
            .and_then(Value::as_object)
            .ok_or_else(|| {
                ProofManifestError::Invalid(format!(
                    "{label}.expected_media must be an object"
                ))
            })?;
        let width = integer(expected.get("width"));
        let height = integer(expected.get("height"));
        let frame_count = integer(expected.get("frame_count"));
        let expected_fps = rate(expected.get("fps"))
            .map_err(|error| ProofManifestError::Invalid(format!("Invalid {label}.expected_media.fps: {error}")))?;
        if width.unwrap_or(0) <= 0 || height.unwrap_or(0) <= 0 || frame_count.unwrap_or(0) <= 0 {
            return invalid(format!(
                "{label}.expected_media dimensions and frame_count must be positive integers"
            ));
        }
        let (width, height, frame_count) = (width.unwrap(), height.unwrap(), frame_count.unwrap());

        let source_asset_ids: Vec<String> = entry
            .get("source_asset_ids")
            .and_then(Value::as_array)
            .map(|values| values.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        let unique = source_asset_ids
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>()
            .len()
            == source_asset_ids.len();
        if source_asset_ids.is_empty() || !unique {
            return invalid(format!(
                "{label}.source_asset_ids must be a non-empty unique string array"
            ));
        }
        let unknown: Vec<String> = source_asset_ids
            .iter()
            .filter(|id| !asset_by_id.contains_key(*id))
            .cloned()
            .collect();
        if !unknown.is_empty() {
            return invalid(format!(
                "{label} references unknown source asset ids: {unknown:?}"
            ));
        }
        let audio_source_id = entry
            .get("audio_source_asset_id")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ProofManifestError::Invalid(format!(
                    "{label}.audio_source_asset_id must be selected in source_asset_ids"
                ))
            })?;
        if !source_asset_ids.iter().any(|id| id == audio_source_id) {
            return invalid(format!(
                "{label}.audio_source_asset_id must be selected in source_asset_ids"
            ));
        }
        let audio_asset = asset_by_id[audio_source_id];
        let audio_role = audio_asset.get("role").and_then(Value::as_str).unwrap_or_default();
        if !AUDIO_ASSET_ROLES.contains(&audio_role) {
            return invalid(format!(
                "{label}.audio_source_asset_id must have one of the audio roles {AUDIO_ASSET_ROLES:?}"
            ));
        }
        let identity_mode = entry
            .get("audio_identity_mode")
            .and_then(Value::as_str)
            .filter(|mode| *mode == "packet" || *mode == "decoded")
            .ok_or_else(|| {
                ProofManifestError::Invalid(format!(
                    "{label}.audio_identity_mode must be packet or decoded"
                ))
            })?;

        let source_path = Path::new(audio_asset["path"].as_str().expect("guarded"));
        if !source_evidence_cache.contains_key(audio_source_id) {
            source_evidence_cache.insert(
                audio_source_id.to_string(),
                collect_media_evidence(source_path, None, None, false)?,
            );
        }
        let source_evidence = &source_evidence_cache[audio_source_id];
        let source_audio = source_evidence.get("audio").cloned().unwrap_or(json!({}));
        let source_rate = source_audio.get("sample_rate").and_then(Value::as_u64);
        let source_channels = source_audio.get("channels").and_then(Value::as_u64);
        if source_rate.unwrap_or(0) == 0 || source_channels.unwrap_or(0) == 0 {
            return invalid(format!(
                "Source audio evidence has invalid layout for {audio_source_id}"
            ));
        }
        let evidence = collect_media_evidence(
            &media_path,
            Some(source_rate.unwrap() as u32),
            Some(source_channels.unwrap() as u32),
            true,
        )?;
        let video = evidence.get("video").cloned().unwrap_or(json!({}));
        let audio_evidence = evidence.get("audio").cloned().unwrap_or(json!({}));

        add_check(
            &mut checks,
            &format!("{label}: declared style"),
            style.map(|style| REQUIRED_STYLES.contains(&style)).unwrap_or(false),
            entry.get("style").cloned().unwrap_or(Value::Null),
            "papier_mache or smooth".to_string(),
        );
        add_check(
            &mut checks,
            &format!("{label}: proof media SHA-256"),
            valid_sha(entry.get("media_sha256")) && entry["media_sha256"].as_str() == Some(&actual_media_hash),
            json!({"declared": entry.get("media_sha256").cloned().unwrap_or(Value::Null), "actual": actual_media_hash}),
            "declared SHA-256 equals actual media bytes".to_string(),
        );
        add_check(
            &mut checks,
            &format!("{label}: render manifest SHA-256"),
            valid_sha(entry.get("render_manifest_sha256"))
                && entry["render_manifest_sha256"].as_str() == Some(&actual_render_manifest_hash),
            json!({"declared": entry.get("render_manifest_sha256").cloned().unwrap_or(Value::Null), "actual": actual_render_manifest_hash}),
            "proof manifest binds exact render-manifest bytes".to_string(),
        );
        let output = render_manifest.get("output");
        add_check(
            &mut checks,
            &format!("{label}: render manifest output binding"),
            manifest_output_path(&render_manifest_path, output).as_deref() == Some(media_path.as_path())
                && output.and_then(Value::as_object).and_then(|output| output.get("sha256")).and_then(Value::as_str)
                    == Some(&actual_media_hash),
            output.cloned().unwrap_or(Value::Null),
            format!("path {}; SHA-256 {actual_media_hash}", media_path.display()),
        );
        add_check(
            &mut checks,
            &format!("{label}: render identity binding"),
            render_manifest["schema_version"] == 1
                && render_manifest["proof_id"].as_str() == proof_id
                && render_manifest["style"].as_str() == style,
            json!({
                "schema_version": render_manifest.get("schema_version").cloned().unwrap_or(Value::Null),
                "proof_id": render_manifest.get("proof_id").cloned().unwrap_or(Value::Null),
                "style": render_manifest.get("style").cloned().unwrap_or(Value::Null),
            }),
            format!("schema 1; proof_id {}; style {}", proof_id.unwrap_or_default(), style.unwrap_or_default()),
        );
        let render_control = render_manifest.get("control");
        add_check(
            &mut checks,
            &format!("{label}: render control binding"),
            render_control
                .and_then(Value::as_object)
                .and_then(|control| control.get("sha256"))
                .and_then(Value::as_str)
                == Some(&actual_control_hash),
            render_control.cloned().unwrap_or(Value::Null),
            actual_control_hash.clone(),
        );
        let declared_assets = render_manifest.get("source_assets").cloned().unwrap_or(Value::Null);
        let expected_assets: Value = source_asset_ids
            .iter()
            .map(|id| {
                (
                    id.clone(),
                    asset_by_id[id].get("sha256").cloned().unwrap_or(Value::Null),
                )
            })
            .collect::<serde_json::Map<String, Value>>()
            .into();
        add_check(
            &mut checks,
            &format!("{label}: raw source hash binding"),
            declared_assets == expected_assets,
            declared_assets.clone(),
            serde_json::to_string(&expected_assets).expect("map serializes"),
        );

        let measured_contract = json!({
            "width": integer(video.get("width")),
            "height": integer(video.get("height")),
            "fps": number(video.get("fps")),
            "frame_count": integer(video.get("frame_count")),
        });
        let expected_contract = json!({
            "width": width,
            "height": height,
            "fps": expected_fps,
            "frame_count": frame_count,
        });
        let geometry_pass = measured_contract["width"] == width
            && measured_contract["height"] == height
            && measured_contract["frame_count"] == frame_count
            && number(video.get("fps"))
                .map(|fps| (fps - expected_fps).abs() <= 1.0e-9)
                .unwrap_or(false);
        add_check(
            &mut checks,
            &format!("{label}: measured media contract"),
            geometry_pass,
            measured_contract.clone(),
            serde_json::to_string(&expected_contract).expect("map serializes"),
        );
        let manifest_media = render_manifest.get("media");
        let manifest_media_pass = manifest_media
            .and_then(Value::as_object)
            .map(|media| {
                integer(media.get("width")) == Some(width)
                    && integer(media.get("height")) == Some(height)
                    && integer(media.get("frame_count")) == Some(frame_count)
                    && number(media.get("fps"))
                        .map(|fps| (fps - expected_fps).abs() <= 1.0e-9)
                        .unwrap_or(false)
            })
            .unwrap_or(false);
        add_check(
            &mut checks,
            &format!("{label}: manifest media contract"),
            manifest_media_pass,
            manifest_media.cloned().unwrap_or(Value::Null),
            serde_json::to_string(&expected_contract).expect("map serializes"),
        );
        add_check(
            &mut checks,
            &format!("{label}: exactly one audio and video stream"),
            evidence["audio_stream_count"].as_u64() == Some(1)
                && evidence["video_stream_count"].as_u64() == Some(1),
            json!({
                "audio": evidence.get("audio_stream_count").cloned().unwrap_or(Value::Null),
                "video": evidence.get("video_stream_count").cloned().unwrap_or(Value::Null),
            }),
            "one audio and one video stream".to_string(),
        );
        add_check(
            &mut checks,
            &format!("{label}: no black frames"),
            evidence["black_frames"].as_u64() == Some(0),
            evidence.get("black_frames").cloned().unwrap_or(Value::Null),
            "0".to_string(),
        );
        let video_start = number(video.get("start"));
        let audio_start = number(audio_evidence.get("start"));
        let start_delta = match (video_start, audio_start) {
            (Some(video_start), Some(audio_start)) => (video_start - audio_start).abs(),
            _ => f64::INFINITY,
        };
        add_check(
            &mut checks,
            &format!("{label}: A/V start alignment"),
            start_delta <= DEFAULT_AV_START_TOLERANCE_SECONDS,
            json!(start_delta),
            format!("<= {DEFAULT_AV_START_TOLERANCE_SECONDS:.3} seconds"),
        );
        let video_duration = number(video.get("duration"));
        let audio_duration = number(audio_evidence.get("duration"));
        let duration_delta = match (video_duration, audio_duration) {
            (Some(video_duration), Some(audio_duration)) => (video_duration - audio_duration).abs(),
            _ => f64::INFINITY,
        };
        add_check(
            &mut checks,
            &format!("{label}: A/V duration alignment"),
            duration_delta <= 1.0 / expected_fps,
            json!(duration_delta),
            "<= one video frame".to_string(),
        );

        let render_audio = render_manifest.get("audio");
        let audio_manifest_pass = render_audio
            .and_then(Value::as_object)
            .map(|render_audio| {
                render_audio.get("source_asset_id").and_then(Value::as_str) == Some(audio_source_id)
                    && render_audio.get("identity_mode").and_then(Value::as_str) == Some(identity_mode)
                    && render_audio.get("decoded_pcm_sha256").and_then(Value::as_str)
                        == evidence.get("decoded_pcm_sha256").and_then(Value::as_str)
                    && (identity_mode != "packet"
                        || render_audio.get("packet_sha256").and_then(Value::as_str)
                            == evidence.get("packet_sha256").and_then(Value::as_str))
            })
            .unwrap_or(false);
        add_check(
            &mut checks,
            &format!("{label}: manifest audio evidence binding"),
            audio_manifest_pass,
            render_audio.cloned().unwrap_or(Value::Null),
            "actual output packet/PCM hashes and declared source/mode".to_string(),
        );
        let decoded_identity = evidence.get("decoded_pcm_sha256").and_then(Value::as_str)
            == source_evidence.get("decoded_pcm_sha256").and_then(Value::as_str)
            && evidence.get("decoded_pcm_frames").and_then(Value::as_u64)
                == source_evidence.get("decoded_pcm_frames").and_then(Value::as_u64);
        add_check(
            &mut checks,
            &format!("{label}: decoded PCM identity"),
            decoded_identity,
            json!({
                "output_sha256": evidence.get("decoded_pcm_sha256").cloned().unwrap_or(Value::Null),
                "source_sha256": source_evidence.get("decoded_pcm_sha256").cloned().unwrap_or(Value::Null),
                "output_frames": evidence.get("decoded_pcm_frames").cloned().unwrap_or(Value::Null),
                "source_frames": source_evidence.get("decoded_pcm_frames").cloned().unwrap_or(Value::Null),
            }),
            "canonical native-source-layout signed-16 PCM and frame count are identical".to_string(),
        );
        if identity_mode == "packet" {
            add_check(
                &mut checks,
                &format!("{label}: encoded audio packet identity"),
                evidence.get("packet_sha256").and_then(Value::as_str)
                    == source_evidence.get("packet_sha256").and_then(Value::as_str),
                json!({
                    "output": evidence.get("packet_sha256").cloned().unwrap_or(Value::Null),
                    "source": source_evidence.get("packet_sha256").cloned().unwrap_or(Value::Null),
                }),
                "encoded audio packet SHA-256 is identical".to_string(),
            );
        }

        normalized.push(json!({
            "id": proof_id,
            "style": style,
            "media_path": media_path.to_string_lossy(),
            "media_sha256": actual_media_hash,
            "render_manifest_path": render_manifest_path.to_string_lossy(),
            "control_sha256": render_control
                .and_then(Value::as_object)
                .and_then(|control| control.get("sha256").cloned())
                .unwrap_or(Value::Null),
            "source_assets": declared_assets,
            "source_asset_ids": source_asset_ids,
            "audio_source_asset_id": audio_source_id,
            "audio_identity_mode": identity_mode,
            "media": measured_contract,
            "black_frames": evidence.get("black_frames").cloned().unwrap_or(Value::Null),
            "av_start_delta_seconds": start_delta,
            "av_duration_delta_seconds": duration_delta,
            "packet_sha256": evidence.get("packet_sha256").cloned().unwrap_or(Value::Null),
            "decoded_pcm_sha256": evidence.get("decoded_pcm_sha256").cloned().unwrap_or(Value::Null),
        }));
    }

    let styles: BTreeSet<&str> = normalized
        .iter()
        .filter_map(|row| row["style"].as_str())
        .collect();
    let styles_match = styles.len() == REQUIRED_STYLES.len()
        && REQUIRED_STYLES.iter().all(|style| styles.contains(style));
    add_check(
        &mut checks,
        "dual proof: required style pair",
        styles_match,
        serde_json::to_value(styles.iter().collect::<Vec<_>>()).expect("styles serialize"),
        serde_json::to_string(&REQUIRED_STYLES).expect("styles serialize"),
    );
    add_check(
        &mut checks,
        "dual proof: one shared actual control hash",
        normalized
            .iter()
            .all(|row| row["control_sha256"].as_str() == Some(&actual_control_hash)),
        json!(normalized
            .iter()
            .map(|row| row["control_sha256"].clone())
            .collect::<Vec<_>>()),
        actual_control_hash.clone(),
    );
    add_check(
        &mut checks,
        "dual proof: matching source assets",
        normalized[0]["source_assets"] == normalized[1]["source_assets"]
            && {
                let first: BTreeSet<String> = normalized[0]["source_asset_ids"]
                    .as_array()
                    .map(|values| values.iter().filter_map(Value::as_str).map(str::to_string).collect())
                    .unwrap_or_default();
                let second: BTreeSet<String> = normalized[1]["source_asset_ids"]
                    .as_array()
                    .map(|values| values.iter().filter_map(Value::as_str).map(str::to_string).collect())
                    .unwrap_or_default();
                first == second
            },
        json!([normalized[0]["source_assets"], normalized[1]["source_assets"]]),
        "identical selected source-asset ids and raw hashes".to_string(),
    );
    add_check(
        &mut checks,
        "dual proof: matching media contract",
        normalized[0]["media"] == normalized[1]["media"],
        json!([normalized[0]["media"], normalized[1]["media"]]),
        "identical dimensions, fps, and frame count for fair A/B review".to_string(),
    );
    add_check(
        &mut checks,
        "dual proof: isolated distinct outputs",
        normalized[0]["media_path"] != normalized[1]["media_path"]
            && normalized[0]["media_sha256"] != normalized[1]["media_sha256"],
        json!([
            {"path": normalized[0]["media_path"], "sha256": normalized[0]["media_sha256"]},
            {"path": normalized[1]["media_path"], "sha256": normalized[1]["media_sha256"]},
        ]),
        "different output paths and different rendered bytes".to_string(),
    );
    add_check(
        &mut checks,
        "dual proof: matching audio contract",
        normalized[0]["audio_source_asset_id"] == normalized[1]["audio_source_asset_id"]
            && normalized[0]["audio_identity_mode"] == normalized[1]["audio_identity_mode"]
            && normalized[0]["decoded_pcm_sha256"] == normalized[1]["decoded_pcm_sha256"]
            && (normalized[0]["audio_identity_mode"].as_str() != Some("packet")
                || normalized[0]["packet_sha256"] == normalized[1]["packet_sha256"]),
        json!(normalized
            .iter()
            .map(|row| {
                json!({
                    "source": row["audio_source_asset_id"],
                    "mode": row["audio_identity_mode"],
                    "packet_sha256": row["packet_sha256"],
                    "decoded_pcm_sha256": row["decoded_pcm_sha256"],
                })
            })
            .collect::<Vec<_>>()),
        "same source, mode, and mode-appropriate audio identity".to_string(),
    );

    let passed = asset_report["passed"].as_bool().unwrap_or(false)
        && checks.iter().all(|check| check["passed"].as_bool().unwrap_or(false));
    let mut report = Map::new();
    report.insert("schema_version".into(), 1.into());
    report.insert("passed".into(), Value::Bool(passed));
    report.insert("repo_root".into(), repo_root.to_string_lossy().into_owned().into());
    report.insert(
        "asset_manifest".into(),
        asset_manifest_path
            .canonicalize()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default()
            .into(),
    );
    report.insert(
        "proof_manifest".into(),
        proof_manifest_path.to_string_lossy().into_owned().into(),
    );
    report.insert(
        "control".into(),
        json!({"path": control_path.to_string_lossy(), "sha256": actual_control_hash}),
    );
    report.insert("assets".into(), asset_report.clone());
    report.insert("proofs".into(), Value::Array(normalized));
    report.insert("checks".into(), Value::Array(checks));
    Ok(Value::Object(report))
}

/// Human-readable Markdown summary of one dual-style validation.
pub fn markdown_report(report: &Value) -> String {
    let mut lines = vec![
        "# Dual-Style Proof Validation".to_string(),
        String::new(),
        format!(
            "Overall result: **{}**",
            if report["passed"].as_bool().unwrap_or(false) { "PASS" } else { "FAIL" }
        ),
        String::new(),
        "| Check | Result | Measured | Requirement |".to_string(),
        "|---|---:|---|---|".to_string(),
    ];
    if let Some(checks) = report["checks"].as_array() {
        for check in checks {
            let measured = serde_json::to_string(&check["measured"]).unwrap_or_default().replace('|', "\\|");
            let expected = check["expected"].as_str().unwrap_or_default().replace('|', "\\|");
            lines.push(format!(
                "| {} | {} | `{measured}` | {expected} |",
                check["name"].as_str().unwrap_or_default(),
                if check["passed"].as_bool().unwrap_or(false) { "PASS" } else { "FAIL" },
            ));
        }
    }
    lines.extend([
        String::new(),
        "## Scope boundary".to_string(),
        String::new(),
        "This report proves byte/hash binding to the selected local asset manifest, repository isolation, manifest/media binding, media geometry and cadence, black-frame absence, A/V boundary alignment, mode-appropriate audio identity, and a shared control/source contract across the two style proofs. It does not independently prove historical origin or natural facial motion; visual acceptance still requires direct review of decoded consecutive frames and normal-speed playback.".to_string(),
        String::new(),
    ]);
    lines.join("\n")
}

/// One complete dual-style packaging request.
#[derive(Debug, Clone)]
pub struct PackageRequest {
    pub repo: PathBuf,
    pub asset_manifest: PathBuf,
    pub control: PathBuf,
    pub audio: PathBuf,
    pub audio_asset_id: String,
    pub expression_asset_id: String,
    pub papier_frames: PathBuf,
    pub smooth_frames: PathBuf,
    pub output: PathBuf,
    pub fps: u32,
}

fn sequence_files(directory: &Path) -> Result<Vec<PathBuf>, ProofManifestError> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(directory)
        .map_err(|error| ProofManifestError::Io(error))?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .map(|name| {
                    name.starts_with("frame_")
                        && name.ends_with(".png")
                        && name[6..name.len() - 4]
                            .bytes()
                            .all(|byte| byte.is_ascii_digit())
                })
                .unwrap_or(false)
        })
        .collect();
    files.sort();
    if files.is_empty() {
        return invalid(format!("No frame_*.png files found in {}", directory.display()));
    }
    let first_width = files[0]
        .file_name()
        .and_then(|name| name.to_str())
        .map(|name| name[6..name.len() - 4].len())
        .unwrap_or(0);
    for (index, path) in files.iter().enumerate() {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        if name[6..name.len() - 4].len() != first_width {
            return invalid(format!(
                "Frame sequence contains an unexpected filename in {}",
                directory.display()
            ));
        }
        let number: usize = name[6..name.len() - 4].parse().unwrap_or(0);
        if number != index + 1 {
            return invalid(format!(
                "Frame sequence is not one fixed-width contiguous run beginning at 1 in {}",
                directory.display()
            ));
        }
    }
    Ok(files)
}

fn verify_geometry(files: &[PathBuf]) -> Result<(u32, u32), ProofManifestError> {
    let mut expected: Option<(u32, u32)> = None;
    for path in files {
        let image = image::open(path)?;
        let size = (image.width(), image.height());
        match expected {
            None => expected = Some(size),
            Some(previous) if previous != size => {
                return invalid(format!(
                    "Frame geometry mismatch: {} is {size:?}, expected {previous:?}",
                    path.display()
                ))
            }
            _ => {}
        }
    }
    let (width, height) = expected.ok_or_else(|| ProofManifestError::Invalid("no frames".into()))?;
    if width.min(height) < 64 || width % 2 != 0 || height % 2 != 0 {
        return invalid(format!(
            "Frame geometry must be even and at least 64 pixels: {width}x{height}"
        ));
    }
    Ok((width, height))
}

fn encode_sequence(
    frames_dir: &Path,
    frame_files: &[PathBuf],
    audio: &Path,
    output: &Path,
    fps: u32,
    frame_count: usize,
) -> Result<(), ProofManifestError> {
    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if output.exists() {
        return invalid(format!(
            "Refusing to overwrite proof media: {}",
            output.display()
        ));
    }
    let first = frame_files[0]
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("frame_1.png");
    let digits = first[6..first.len() - 4].len();
    let pattern = frames_dir.join(format!("frame_%0{digits}d.png"));
    run(
        Command::new(require_binary("ffmpeg")?)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-framerate",
                &fps.to_string(),
                "-start_number",
                "1",
                "-i",
            ])
            .arg(&pattern)
            .arg(audio)
            .args([
                "-map",
                "0:v:0",
                "-map",
                "1:a:0",
                "-frames:v",
                &frame_count.to_string(),
                "-c:v",
                "libx264",
                "-preset",
                "medium",
                "-crf",
                "14",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "copy",
                "-movflags",
                "+faststart",
            ])
            .arg(output),
        false,
    )?;
    Ok(())
}

fn percentile(values: &[f64], fraction: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut ordered = values.to_vec();
    ordered.sort_by(|a, b| a.total_cmp(b));
    let position = (ordered.len() - 1) as f64 * fraction;
    let lower = position.floor() as usize;
    let upper = position.ceil() as usize;
    if lower == upper {
        return ordered[lower];
    }
    let weight = position - lower as f64;
    ordered[lower] * (1.0 - weight) + ordered[upper] * weight
}

fn mean(values: &[f64]) -> f64 {
    if values.is_empty() {
        0.0
    } else {
        values.iter().sum::<f64>() / values.len() as f64
    }
}

fn population_std(values: &[f64]) -> f64 {
    if values.len() < 2 {
        return 0.0;
    }
    let average = mean(values);
    let variance = values.iter().map(|value| (value - average).powi(2)).sum::<f64>() / values.len() as f64;
    variance.sqrt()
}

fn motion_metrics(files: &[PathBuf]) -> Result<Value, ProofManifestError> {
    // Cadence evidence hashes normalized decoded RGB pixels, because
    // byte-level file hashes can differ even when two held exposures decode
    // to identical pixels.
    let mut digests: Vec<String> = Vec::new();
    let mut full_mad: Vec<f64> = Vec::new();
    let mut mouth_mad: Vec<f64> = Vec::new();
    let mut mouth_luma: Vec<f64> = Vec::new();
    let mut previous_small: Option<image::RgbImage> = None;
    let mut previous_mouth: Option<image::RgbImage> = None;
    for path in files {
        let rgb = image::open(path)?.to_rgb8();
        use sha2::Digest;
        let mut hasher = sha2::Sha256::default();
        hasher.update(rgb.as_raw());
        digests.push(format!("{:x}", hasher.finalize()));
        let (width, height) = rgb.dimensions();
        let small = image::imageops::resize(
            &rgb,
            160,
            160,
            image::imageops::FilterType::Triangle,
        );
        let mouth_region = image::imageops::crop(
            &mut rgb.clone(),
            (width as f64 * 0.34).round() as u32,
            (height as f64 * 0.49).round() as u32,
            ((width as f64 * 0.66).round() as u32).saturating_sub((width as f64 * 0.34).round() as u32),
            ((height as f64 * 0.70).round() as u32).saturating_sub((height as f64 * 0.49).round() as u32),
        )
        .to_image();
        let mouth = image::imageops::resize(
            &mouth_region,
            96,
            64,
            image::imageops::FilterType::Triangle,
        );
        let luma_mean = {
            let mut sum = 0.0_f64;
            for pixel in mouth.pixels() {
                sum += 0.299 * pixel.0[0] as f64 + 0.587 * pixel.0[1] as f64 + 0.114 * pixel.0[2] as f64;
            }
            sum / (mouth.width() * mouth.height()) as f64 / 255.0
        };
        mouth_luma.push(luma_mean);
        if let (Some(previous_small), Some(previous_mouth)) = (previous_small.as_ref(), previous_mouth.as_ref()) {
            let full_difference = mean_absolute_difference(&small, previous_small);
            full_mad.push(full_difference);
            mouth_mad.push(mean_absolute_difference(&mouth, previous_mouth));
        }
        previous_small = Some(small);
        previous_mouth = Some(mouth);
    }
    let duplicate_transitions = digests
        .windows(2)
        .filter(|window| window[0] == window[1])
        .count() as u64;
    let first_differences: Vec<f64> = mouth_luma.windows(2).map(|window| window[1] - window[0]).collect();
    let second_differences: Vec<f64> = first_differences
        .windows(2)
        .map(|window| window[1] - window[0])
        .collect();
    let transitions = (files.len() as u64 - 1).max(1);
    let rounded = |value: f64| (value * 1.0e8).round() / 1.0e8;
    Ok(json!({
        "frame_count": files.len(),
        "unique_frame_count": digests.iter().cloned().collect::<BTreeSet<_>>().len(),
        "unique_frame_ratio": rounded(digests.iter().cloned().collect::<BTreeSet<_>>().len() as f64 / files.len() as f64),
        "exact_duplicate_transitions": duplicate_transitions,
        "exact_duplicate_transition_ratio": rounded(duplicate_transitions as f64 / transitions as f64),
        "full_frame_temporal_mad_mean": rounded(mean(&full_mad)),
        "full_frame_temporal_mad_p95": rounded(percentile(&full_mad, 0.95)),
        "mouth_temporal_mad_mean": rounded(mean(&mouth_mad)),
        "mouth_temporal_mad_p95": rounded(percentile(&mouth_mad, 0.95)),
        "mouth_luma_std": rounded(population_std(&mouth_luma)),
        "mouth_motion_second_difference_p95": rounded(percentile(&second_differences.iter().map(|value| value.abs()).collect::<Vec<_>>(), 0.95)),
    }))
}

fn mean_absolute_difference(current: &image::RgbImage, previous: &image::RgbImage) -> f64 {
    let (width, height) = current.dimensions();
    let mut sum = 0.0_f64;
    for y in 0..height {
        for x in 0..width {
            let a = current.get_pixel(x, y).0;
            let b = previous.get_pixel(x, y).0;
            for channel in 0..3 {
                sum += (a[channel] as i64 - b[channel] as i64).unsigned_abs() as f64;
            }
        }
    }
    sum / (width * height * 3 * 255) as f64
}

fn contact_sheet(
    style_files: &BTreeMap<String, Vec<PathBuf>>,
    output: &Path,
    fps: u32,
) -> Result<(), ProofManifestError> {
    const CONTACT_TIMES: [f64; 8] = [0.0, 1.200375, 2.000625, 2.3340625, 2.493975, 4.134625, 5.335, 10.8700625];
    let cell_width = 240u32;
    let cell_height = 264u32;
    let mut sheet = image::RgbImage::from_pixel(
        cell_width * CONTACT_TIMES.len() as u32,
        cell_height * style_files.len() as u32,
        image::Rgb([0x17, 0x13, 0x0f]),
    );
    for (row, (_style, files)) in style_files.iter().enumerate() {
        for (column, seconds) in CONTACT_TIMES.iter().enumerate() {
            let index = (seconds * fps as f64).round() as usize;
            let index = index.min(files.len() - 1);
            let image = image::open(&files[index])?.to_rgb8();
            let thumbnail = image::imageops::resize(
                &image,
                cell_width,
                cell_height - 24,
                image::imageops::FilterType::Lanczos3,
            );
            let x = column as u32 * cell_width + (cell_width - thumbnail.width()) / 2;
            let y = row as u32 * cell_height + 20 + (cell_height - 24 - thumbnail.height()) / 2;
            image::imageops::overlay(&mut sheet, &thumbnail, x as i64, y as i64);
        }
    }
    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent)?;
    }
    sheet.save(output)?;
    Ok(())
}

fn motion_markdown(payload: &Value) -> String {
    let mut lines = vec![
        "# Dual-Style Motion Back-test".to_string(),
        String::new(),
        format!(
            "Overall result: **{}**",
            if payload["passed"].as_bool().unwrap_or(false) { "PASS" } else { "FAIL" }
        ),
        String::new(),
        "| Check | Result | Measured | Requirement |".to_string(),
        "|---|---:|---:|---|".to_string(),
    ];
    if let Some(checks) = payload["checks"].as_array() {
        for check in checks {
            lines.push(format!(
                "| {} | {} | `{}` | {} |",
                check["name"].as_str().unwrap_or_default(),
                if check["passed"].as_bool().unwrap_or(false) { "PASS" } else { "FAIL" },
                serde_json::to_string(&check["measured"]).unwrap_or_default(),
                check["expected"].as_str().unwrap_or_default(),
            ));
        }
    }
    lines.extend([
        String::new(),
        "This back-test distinguishes held stop-motion cadence from continuous motion and confirms visible mouth-region activity. It is not a phoneme-aligned linguistic accuracy score.".to_string(),
        String::new(),
    ]);
    lines.join("\n")
}

fn write_json(path: &Path, payload: &Value) -> Result<(), ProofManifestError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(
        path,
        format!("{}\n", serde_json::to_string_pretty(payload).expect("payload serializes")),
    )?;
    Ok(())
}

/// Encode, bind, back-test, and package a matched dual-style proof.
///
/// This command consumes two already-rendered PNG sequences plus the
/// immutable source narration. It never writes beside a source asset. The
/// original audio packets are stream-copied into each MOV, and every
/// delivered artifact is written below a new, caller-selected output
/// directory.
pub fn package(request: &PackageRequest) -> Result<Value, ProofManifestError> {
    let repo = request.repo.canonicalize()?;
    let output = request.output.canonicalize().unwrap_or_else(|_| request.output.clone());
    if output.exists() {
        return invalid(format!(
            "Refusing to overwrite an existing proof directory: {}",
            output.display()
        ));
    }
    std::fs::create_dir_all(&output)?;

    let asset_report = validate_private_assets(&repo, &request.asset_manifest, None)
        .map_err(|error| ProofManifestError::Invalid(error.to_string()))?;
    if !asset_report["passed"].as_bool().unwrap_or(false) {
        return invalid("Private asset guard failed");
    }
    let assets: BTreeMap<String, Value> = asset_report["assets"]
        .as_array()
        .map(|values| {
            values
                .iter()
                .filter_map(|asset| asset["id"].as_str().map(|id| (id.to_string(), asset.clone())))
                .collect()
        })
        .unwrap_or_default();
    for required in [&request.audio_asset_id, &request.expression_asset_id] {
        if !assets.contains_key(required) {
            return invalid(format!("Unknown selected private asset id: {required}"));
        }
    }
    let audio = Path::new(assets[&request.audio_asset_id]["path"].as_str().expect("guarded")).to_path_buf();
    let requested_audio = request.audio.canonicalize().unwrap_or_else(|_| request.audio.clone());
    if audio.canonicalize().unwrap_or_else(|_| audio.clone()) != requested_audio {
        return invalid("--audio does not resolve to the selected private audio asset");
    }

    let control_source = request.control.canonicalize()?;
    let control_copy = output.join("control").join("claymation-controls.json");
    std::fs::create_dir_all(control_copy.parent().expect("control parent"))?;
    std::fs::copy(&control_source, &control_copy)?;
    let control_hash = sha256_file(&control_copy)?;

    let style_files: BTreeMap<String, Vec<PathBuf>> = BTreeMap::from([
        ("papier_mache".to_string(), sequence_files(&request.papier_frames)?),
        ("smooth".to_string(), sequence_files(&request.smooth_frames)?),
    ]);
    if style_files["papier_mache"].len() != style_files["smooth"].len() {
        return invalid("Dual-style frame sequences have different frame counts");
    }
    let papier_geometry = verify_geometry(&style_files["papier_mache"])?;
    let smooth_geometry = verify_geometry(&style_files["smooth"])?;
    if papier_geometry != smooth_geometry {
        return invalid(format!(
            "Dual-style frame sequences have different geometry: {papier_geometry:?} vs {smooth_geometry:?}"
        ));
    }
    let (width, height) = papier_geometry;
    let frame_count = style_files["papier_mache"].len();

    let source_asset_ids = vec![request.audio_asset_id.clone(), request.expression_asset_id.clone()];
    let source_hashes: Value = source_asset_ids
        .iter()
        .map(|id| (id.clone(), assets[id]["sha256"].clone()))
        .collect::<serde_json::Map<String, Value>>()
        .into();
    let source_evidence = collect_media_evidence(&audio, None, None, false)?;
    let sample_rate = source_evidence["audio"]["sample_rate"].as_u64().unwrap_or(0) as u32;
    let channels = source_evidence["audio"]["channels"].as_u64().unwrap_or(0) as u32;

    let mut proof_entries: Vec<Value> = Vec::new();
    let mut media_paths: BTreeMap<String, PathBuf> = BTreeMap::new();
    for style in REQUIRED_STYLES {
        let style_slug = style.replace('_', "-");
        let style_output = output.join(style);
        let media = style_output.join(format!("portrait-{style_slug}.mov"));
        encode_sequence(
            match style {
                "papier_mache" => &request.papier_frames,
                _ => &request.smooth_frames,
            },
            &style_files[style],
            &audio,
            &media,
            request.fps,
            frame_count,
        )?;
        let evidence = collect_media_evidence(&media, Some(sample_rate), Some(channels), true)?;
        let mut manifest = Map::new();
        manifest.insert("schema_version".into(), 1.into());
        manifest.insert("proof_id".into(), format!("{style}_proof").into());
        manifest.insert("style".into(), style.into());
        manifest.insert(
            "output".into(),
            json!({"path": media.file_name().and_then(|name| name.to_str()).unwrap_or_default(), "sha256": sha256_file(&media)?}),
        );
        manifest.insert("control".into(), json!({"sha256": control_hash}));
        manifest.insert("source_assets".into(), source_hashes.clone());
        manifest.insert(
            "media".into(),
            json!({"width": width, "height": height, "fps": request.fps, "frame_count": frame_count}),
        );
        manifest.insert(
            "audio".into(),
            json!({
                "source_asset_id": request.audio_asset_id,
                "identity_mode": "packet",
                "packet_sha256": evidence["packet_sha256"],
                "decoded_pcm_sha256": evidence["decoded_pcm_sha256"],
            }),
        );
        manifest.insert(
            "render_evidence".into(),
            json!({
                "black_frames": evidence["black_frames"],
                "video_codec": evidence["video"]["codec"],
                "audio_codec": evidence["audio"]["codec"],
                "av_start_delta_seconds": (evidence["video"]["start"].as_f64().unwrap_or(0.0) - evidence["audio"]["start"].as_f64().unwrap_or(0.0)).abs(),
                "av_duration_delta_seconds": (evidence["video"]["duration"].as_f64().unwrap_or(0.0) - evidence["audio"]["duration"].as_f64().unwrap_or(0.0)).abs(),
            }),
        );
        let render_manifest = style_output.join(format!("portrait-{style_slug}.render.json"));
        write_json(&render_manifest, &Value::Object(manifest))?;
        let poster = style_output.join(format!("portrait-{style_slug}-poster.png"));
        std::fs::copy(&style_files[style][frame_count / 2], &poster)?;
        proof_entries.push(json!({
            "id": format!("{style}_proof"),
            "style": style,
            "media_path": media.strip_prefix(&output).map(|path| path.to_string_lossy()).unwrap_or_default(),
            "media_sha256": sha256_file(&media)?,
            "render_manifest_path": render_manifest.strip_prefix(&output).map(|path| path.to_string_lossy()).unwrap_or_default(),
            "render_manifest_sha256": sha256_file(&render_manifest)?,
            "source_asset_ids": source_asset_ids,
            "audio_source_asset_id": request.audio_asset_id,
            "audio_identity_mode": "packet",
            "expected_media": {
                "width": width,
                "height": height,
                "fps": request.fps,
                "frame_count": frame_count,
            },
        }));
        media_paths.insert(style.to_string(), media);
    }

    let proof_manifest = output.join("dual-style-proof.json");
    write_json(
        &proof_manifest,
        &json!({
            "schema_version": 1,
            "control": {"path": control_copy.strip_prefix(&output).map(|path| path.to_string_lossy()).unwrap_or_default(), "sha256": control_hash},
            "proofs": proof_entries,
        }),
    )?;
    let validation = validate_dual_style_proof(&repo, &request.asset_manifest, &proof_manifest)?;
    write_json(&output.join("dual-style-validation.json"), &validation)?;
    std::fs::write(
        output.join("dual-style-validation.md"),
        markdown_report(&validation),
    )?;

    let metrics: BTreeMap<String, Value> = style_files
        .iter()
        .map(|(style, files)| Ok((style.clone(), motion_metrics(files)?)))
        .collect::<Result<_, ProofManifestError>>()?;
    let papier = &metrics["papier_mache"];
    let smooth = &metrics["smooth"];
    let motion_checks = vec![
        json!({
            "name": "papier-mache uses held stop-motion cadence",
            "passed": papier["exact_duplicate_transition_ratio"].as_f64().unwrap_or(0.0) >= 0.30,
            "measured": papier["exact_duplicate_transition_ratio"],
            "expected": ">= 0.30 exact duplicate consecutive transitions",
        }),
        json!({
            "name": "smooth style evaluates continuously",
            "passed": smooth["exact_duplicate_transition_ratio"].as_f64().unwrap_or(1.0) <= 0.05,
            "measured": smooth["exact_duplicate_transition_ratio"],
            "expected": "<= 0.05 exact duplicate consecutive transitions",
        }),
        json!({
            "name": "papier-mache has visible localized mouth activity",
            "passed": papier["mouth_luma_std"].as_f64().unwrap_or(0.0) >= 0.0025,
            "measured": papier["mouth_luma_std"],
            "expected": ">= 0.0025 normalized mouth luminance standard deviation",
        }),
        json!({
            "name": "smooth style has visible localized mouth activity",
            "passed": smooth["mouth_luma_std"].as_f64().unwrap_or(0.0) >= 0.0025,
            "measured": smooth["mouth_luma_std"],
            "expected": ">= 0.0025 normalized mouth luminance standard deviation",
        }),
        json!({
            "name": "styles are temporally distinct",
            "passed": papier["exact_duplicate_transition_ratio"].as_f64().unwrap_or(0.0)
                > smooth["exact_duplicate_transition_ratio"].as_f64().unwrap_or(1.0) + 0.20,
            "measured": json!({
                "papier_mache": papier["exact_duplicate_transition_ratio"],
                "smooth": smooth["exact_duplicate_transition_ratio"],
            }),
            "expected": "papier-mache duplicate ratio exceeds smooth by > 0.20",
        }),
    ];
    let motion_report = json!({
        "schema_version": 1,
        "passed": motion_checks.iter().all(|check| check["passed"].as_bool().unwrap_or(false)),
        "metrics": metrics,
        "checks": motion_checks,
    });
    write_json(&output.join("motion-backtest.json"), &motion_report)?;
    std::fs::write(
        output.join("motion-backtest.md"),
        motion_markdown(&motion_report),
    )?;
    contact_sheet(&style_files, &output.join("dual-style-contact-sheet.png"), request.fps)?;

    let passed = validation["passed"].as_bool().unwrap_or(false)
        && motion_report["passed"].as_bool().unwrap_or(false);
    let result = json!({
        "schema_version": 1,
        "passed": passed,
        "output": output.to_string_lossy(),
        "proof_manifest": proof_manifest.to_string_lossy(),
        "media": media_paths
            .iter()
            .map(|(style, path)| (style.clone(), path.to_string_lossy().into_owned()))
            .collect::<BTreeMap<String, String>>(),
        "validation_passed": validation["passed"],
        "motion_backtest_passed": motion_report["passed"],
    });
    write_json(&output.join("package-result.json"), &result)?;
    Ok(result)
}
