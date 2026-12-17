//! Prove that private source assets remain local, isolated, and untracked.
//!
//! The private asset manifest is deliberately a local input to this command.
//! It may live outside the repository or in an ignored local-only directory,
//! but raw asset files themselves must resolve outside the repository. A
//! version-1 manifest has this shape:
//!
//! ```json
//! {
//!   "schema_version": 1,
//!   "assets": [
//!     {
//!       "id": "voice_fixture",
//!       "role": "audio",
//!       "path": "/absolute/private/path/voice.mp3",
//!       "sha256": "...64 lowercase hex characters..."
//!     }
//!   ]
//! }
//! ```
//!
//! Every asset is independently path- and hash-bound. Git-tracked files are
//! checked for private basenames, absolute paths, exact raw-file hashes, and
//! deterministic raw-content fingerprints. Hashes themselves are not
//! considered secret: they are the provenance identifiers used by render
//! manifests.

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use avatar_core::hash::sha256_file;

/// Errors raised when the local private-asset manifest is malformed or a
/// Git query fails.
#[derive(Debug)]
pub enum AssetManifestError {
    Invalid(String),
    Io(std::io::Error),
}

impl std::fmt::Display for AssetManifestError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AssetManifestError::Invalid(message) => write!(formatter, "{message}"),
            AssetManifestError::Io(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for AssetManifestError {}

impl From<std::io::Error> for AssetManifestError {
    fn from(error: std::io::Error) -> Self {
        AssetManifestError::Io(error)
    }
}

fn invalid<T>(message: impl Into<String>) -> Result<T, AssetManifestError> {
    Err(AssetManifestError::Invalid(message.into()))
}

const RAW_MEDIA_SUFFIXES: [&str; 23] = [
    ".aac", ".aif", ".aiff", ".alac", ".exr", ".flac", ".gif", ".hdr", ".heic", ".jpeg", ".jpg",
    ".m4a", ".mkv", ".mov", ".mp3", ".mp4", ".ogg", ".png", ".tif", ".tiff", ".wav", ".webm",
    ".webp",
];
const FORBIDDEN_TRACKED_ROOTS: [&str; 8] = [
    ".private",
    "artifacts",
    "frames",
    "outputs",
    "private",
    "private-assets",
    "private_assets",
    "renders",
];
const LFS_POINTER_PREFIX: &[u8] = b"version https://git-lfs.github.com/spec/v1\n";
const FINGERPRINT_BYTES: usize = 16 * 1024;
const MAX_DIRECT_FINGERPRINT_BYTES: usize = 3 * FINGERPRINT_BYTES;

fn is_within(path: &Path, directory: &Path) -> bool {
    path.starts_with(directory)
}

fn add_check(checks: &mut Vec<Value>, name: &str, passed: bool, measured: Value, expected: &str) {
    let mut check = Map::new();
    check.insert("name".into(), name.into());
    check.insert("passed".into(), passed.into());
    check.insert("measured".into(), measured);
    check.insert("expected".into(), expected.into());
    checks.push(Value::Object(check));
}

/// Load and shape-check one private asset manifest.
pub fn load_asset_manifest(path: &Path) -> Result<Value, AssetManifestError> {
    let text = std::fs::read_to_string(path).map_err(|error| {
        AssetManifestError::Invalid(format!(
            "Cannot read private asset manifest {}: {error}",
            path.display()
        ))
    })?;
    let payload: Value = serde_json::from_str(&text).map_err(|error| {
        AssetManifestError::Invalid(format!(
            "Cannot read private asset manifest {}: {error}",
            path.display()
        ))
    })?;
    if !payload.is_object() {
        return invalid("Private asset manifest root must be a JSON object");
    }
    if payload["schema_version"] != 1 {
        return invalid("Private asset manifest schema_version must be 1");
    }
    let assets = payload["assets"].as_array().filter(|assets| !assets.is_empty());
    if assets.is_none() {
        return invalid("Private asset manifest assets must be a non-empty array");
    }
    Ok(payload)
}

/// Enumerate Git-tracked files below the repository root.
pub fn git_tracked_files(repo_root: &Path) -> Result<Vec<PathBuf>, AssetManifestError> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["ls-files", "-z", "--cached"])
        .output()
        .map_err(|error| AssetManifestError::Io(error))?;
    if !output.status.success() {
        return invalid(format!(
            "Unable to enumerate Git-tracked files: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
        .map(|entry| repo_root.join(String::from_utf8_lossy(entry).into_owned()))
        .collect())
}

fn git_index_payload(repo_root: &Path, tracked_path: &Path) -> Vec<u8> {
    if !is_within(tracked_path, repo_root) {
        return Vec::new();
    }
    let Ok(relative) = tracked_path.strip_prefix(repo_root) else {
        return Vec::new();
    };
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .arg("show")
        .arg(format!(":{}", relative.to_string_lossy()))
        .output();
    match output {
        Ok(process) if process.status.success() => process.stdout,
        _ => Vec::new(),
    }
}

fn fingerprints(path: &Path) -> Result<Vec<Vec<u8>>, AssetManifestError> {
    let size = std::fs::metadata(path)?.len() as usize;
    if size == 0 {
        return Ok(Vec::new());
    }
    let mut handle = std::fs::File::open(path)?;
    if size <= MAX_DIRECT_FINGERPRINT_BYTES {
        let mut payload = Vec::with_capacity(size);
        handle.read_to_end(&mut payload)?;
        // Tiny common strings are not useful fingerprints. Exact-file hash
        // matching still protects small source files.
        return Ok(if payload.len() >= 16 { vec![payload] } else { Vec::new() });
    }
    let mut fragments: Vec<Vec<u8>> = Vec::new();
    let middle = (size - FINGERPRINT_BYTES) / 2;
    for offset in [0usize, middle, size - FINGERPRINT_BYTES] {
        use std::io::Seek;
        handle.seek(std::io::SeekFrom::Start(offset as u64))?;
        let mut fragment = vec![0u8; FINGERPRINT_BYTES];
        handle.read_exact(&mut fragment)?;
        if !fragment.is_empty() && !fragments.contains(&fragment) {
            fragments.push(fragment);
        }
    }
    Ok(fragments)
}

fn resolve_tracked(_repo_root: &Path, paths: &[PathBuf]) -> Vec<PathBuf> {
    paths
        .iter()
        .map(|value| value.canonicalize().unwrap_or_else(|_| value.clone()))
        .collect()
}

fn read_tracked_payload(
    repo_root: &Path,
    tracked_path: &Path,
    use_git_index: bool,
) -> Vec<u8> {
    if use_git_index {
        return git_index_payload(repo_root, tracked_path);
    }
    match std::fs::symlink_metadata(tracked_path) {
        Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => {
            std::fs::read(tracked_path).unwrap_or_default()
        }
        _ => Vec::new(),
    }
}

fn approved_inline_blend(
    repo_root: &Path,
    tracked_path: &Path,
    payload: &[u8],
    use_git_index: bool,
) -> bool {
    let Ok(relative) = tracked_path.strip_prefix(repo_root) else {
        return false;
    };
    let parts: Vec<_> = relative.components().collect();
    if parts.len() < 2
        || parts[0].as_os_str() != "blender"
        || parts[1].as_os_str() != "scenes"
    {
        return false;
    }
    let sidecar_path = tracked_path.with_extension("scene.json");
    let sidecar_payload = if use_git_index {
        git_index_payload(repo_root, &sidecar_path)
    } else {
        match std::fs::symlink_metadata(&sidecar_path) {
            Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => {
                std::fs::read(&sidecar_path).unwrap_or_default()
            }
            _ => Vec::new(),
        }
    };
    let Ok(sidecar) = serde_json::from_slice::<Value>(&sidecar_payload) else {
        return false;
    };
    let blend = sidecar.get("blend");
    let Some(blend) = blend.and_then(Value::as_object) else {
        return false;
    };
    blend.get("path").and_then(Value::as_str) == Some(
        tracked_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(""),
    ) && blend
        .get("sha256")
        .and_then(Value::as_str)
        .map(|declared| declared == &sha256_hex_bytes(payload))
        .unwrap_or(false)
        && blend.get("git_storage").and_then(Value::as_str) == Some("git")
        && blend.get("private_source_assets_embedded") == Some(&Value::Bool(false))
        && blend.get("packed_images") == Some(&Value::from(0))
        && blend.get("sound_datablocks") == Some(&Value::from(0))
        && blend.get("movie_datablocks") == Some(&Value::from(0))
}

fn sha256_hex_bytes(payload: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(payload);
    format!("{:x}", hasher.finalize())
}

fn repository_policy_leaks(
    repo_root: &Path,
    tracked: &[PathBuf],
    use_git_index: bool,
) -> Vec<BTreeMap<String, String>> {
    // Apply a conservative policy that can run in CI without private assets.
    // This cannot prove equality against unknown source bytes. It prevents
    // the high-risk repository shapes instead: tracked local/private/output
    // roots, tracked raw media, unbound `.blend` binaries, and LFS objects
    // other than the explicitly permitted Blender authoring file.
    let mut leaks: Vec<BTreeMap<String, String>> = Vec::new();
    for tracked_path in tracked {
        let relative_path = if is_within(tracked_path, repo_root) {
            tracked_path
                .strip_prefix(repo_root)
                .unwrap_or(tracked_path)
                .to_path_buf()
        } else {
            tracked_path.clone()
        };
        let relative = relative_path.to_string_lossy().into_owned();
        let parts: Vec<String> = relative_path
            .components()
            .map(|part| part.as_os_str().to_string_lossy().to_lowercase())
            .collect();
        if parts.iter().any(|part| FORBIDDEN_TRACKED_ROOTS.contains(&part.as_str())) {
            let mut leak = BTreeMap::new();
            leak.insert("tracked_file".to_string(), relative.clone());
            leak.insert(
                "kind".to_string(),
                "file below local/private/output root".to_string(),
            );
            leaks.push(leak);
        }
        if parts.len() >= 2 && parts[0] == "jobs" && parts[1] == "local" {
            let mut leak = BTreeMap::new();
            leak.insert("tracked_file".to_string(), relative.clone());
            leak.insert("kind".to_string(), "file below jobs/local root".to_string());
            leaks.push(leak);
        }
        let payload = read_tracked_payload(repo_root, tracked_path, use_git_index);
        if payload.is_empty() {
            continue;
        }
        let prefix: Vec<u8> = payload.iter().take(256).cloned().collect();
        let is_lfs_pointer = prefix.starts_with(LFS_POINTER_PREFIX);
        let suffix = relative_path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(|extension| format!(".{extension}").to_lowercase())
            .unwrap_or_default();
        let approved_blend = suffix == ".blend"
            && !is_lfs_pointer
            && approved_inline_blend(repo_root, tracked_path, &payload, use_git_index);
        if RAW_MEDIA_SUFFIXES.contains(&suffix.as_str()) {
            let mut leak = BTreeMap::new();
            leak.insert("tracked_file".to_string(), relative.clone());
            leak.insert("kind".to_string(), "raw media extension tracked".to_string());
            leaks.push(leak);
        }
        if suffix == ".blend" && !(is_lfs_pointer || approved_blend) {
            let mut leak = BTreeMap::new();
            leak.insert("tracked_file".to_string(), relative.clone());
            leak.insert(
                "kind".to_string(),
                "raw Blender binary lacks an approved hash-bound sidecar".to_string(),
            );
            leaks.push(leak);
        }
        if is_lfs_pointer && suffix != ".blend" {
            let mut leak = BTreeMap::new();
            leak.insert("tracked_file".to_string(), relative.clone());
            leak.insert(
                "kind".to_string(),
                "LFS object is not an approved .blend authoring file".to_string(),
            );
            leaks.push(leak);
        }
        let raw_signatures: [&[u8]; 6] = [
            b"\x89PNG\r\n\x1a\n",
            b"\xff\xd8\xff",
            b"ID3",
            b"fLaC",
            b"OggS",
            b"BLENDER",
        ];
        let riff_media = prefix.starts_with(b"RIFF")
            && prefix.len() >= 12
            && (prefix[8..12] == *b"WAVE" || prefix[8..12] == *b"AVI ");
        let iso_media = prefix.len() >= 12 && prefix[4..8] == *b"ftyp";
        if (raw_signatures.iter().any(|signature| prefix.starts_with(signature))
            || riff_media
            || iso_media)
            && !(is_lfs_pointer || approved_blend)
        {
            let mut leak = BTreeMap::new();
            leak.insert("tracked_file".to_string(), relative.clone());
            leak.insert(
                "kind".to_string(),
                "raw media or Blender magic bytes tracked".to_string(),
            );
            leaks.push(leak);
        }
    }
    let unique: Vec<BTreeMap<String, String>> = leaks
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    unique
}

/// Run the source-agnostic privacy policy used by clean CI checkouts.
pub fn validate_repository_policy(
    repo_root: &Path,
    tracked_files: Option<&[PathBuf]>,
) -> Result<Value, AssetManifestError> {
    let repo_root = repo_root.canonicalize()?;
    let use_git_index = tracked_files.is_none();
    let tracked = match tracked_files {
        None => git_tracked_files(&repo_root)?,
        Some(paths) => resolve_tracked(&repo_root, paths),
    };
    let leaks = repository_policy_leaks(&repo_root, &tracked, use_git_index);
    let mut checks: Vec<Value> = Vec::new();
    add_check(
        &mut checks,
        "repository: source-agnostic private-media policy",
        leaks.is_empty(),
        serde_json::to_value(&leaks).expect("leak records serialize"),
        "no tracked local/private/output roots, raw media, unbound .blend binary, or non-.blend LFS object",
    );
    let mut report = Map::new();
    report.insert("schema_version".into(), 1.into());
    report.insert("mode".into(), "repository_policy".into());
    report.insert("passed".into(), Value::Bool(leaks.is_empty()));
    report.insert("repo_root".into(), repo_root.to_string_lossy().into_owned().into());
    report.insert("asset_manifest".into(), Value::Null);
    report.insert("assets".into(), Value::Array(vec![]));
    report.insert("tracked_file_count".into(), tracked.len().into());
    report.insert("checks".into(), Value::Array(checks));
    report.insert(
        "scope_boundary".into(),
        "Source-agnostic CI policy only; provide --asset-manifest for raw-hash and private-name/content equality checks."
            .into(),
    );
    Ok(Value::Object(report))
}

/// Validate private assets and return a machine-readable check report.
///
/// `tracked_files` is injectable for deterministic tests. Production callers
/// pass `None` and the Git index is inspected with `git ls-files`.
pub fn validate_private_assets(
    repo_root: &Path,
    manifest_path: &Path,
    tracked_files: Option<&[PathBuf]>,
) -> Result<Value, AssetManifestError> {
    let repo_root = repo_root.canonicalize()?;
    let manifest_path = manifest_path.canonicalize()?;
    let manifest = load_asset_manifest(&manifest_path)?;
    let mut checks: Vec<Value> = Vec::new();
    let mut normalized_assets: Vec<Map<String, Value>> = Vec::new();
    let mut ids: HashSet<String> = HashSet::new();
    let mut resolved_paths: HashSet<PathBuf> = HashSet::new();
    let id_pattern = regex_free_id_check();

    for (index, raw) in manifest["assets"]
        .as_array()
        .expect("validated above")
        .iter()
        .enumerate()
    {
        let mut label = format!("asset[{index}]");
        if !raw.is_object() {
            add_check(
                &mut checks,
                &format!("{label}: object"),
                false,
                json!(raw.as_str().unwrap_or("unknown")),
                "JSON object",
            );
            continue;
        }
        let asset_id = raw["id"].as_str();
        let role = raw
            .get("role")
            .or_else(|| raw.get("kind"))
            .cloned()
            .unwrap_or(Value::Null);
        let path_value = raw["path"].as_str();
        let expected_hash = raw["sha256"].as_str();
        let valid_id = asset_id
            .map(|id| id_pattern(id))
            .unwrap_or(false);
        add_check(
            &mut checks,
            &format!("{label}: stable id"),
            valid_id && !ids.contains(&asset_id.unwrap_or_default().to_string()),
            asset_id.into(),
            "unique lower_snake_case id",
        );
        if valid_id {
            ids.insert(asset_id.unwrap_or_default().to_string());
            label = asset_id.unwrap_or_default().to_string();
        }
        add_check(
            &mut checks,
            &format!("{label}: role"),
            role.as_str().map(|role| !role.trim().is_empty()).unwrap_or(false),
            role.clone(),
            "non-empty role",
        );
        let valid_path = path_value.map(|value| !value.is_empty()).unwrap_or(false);
        add_check(
            &mut checks,
            &format!("{label}: source path syntax"),
            valid_path,
            raw["path"].clone(),
            "non-empty path",
        );
        if !valid_path {
            continue;
        }
        let provided = PathBuf::from(path_value.unwrap_or_default());
        let lexical = if provided.is_absolute() {
            provided.clone()
        } else {
            manifest_path.parent().unwrap_or(Path::new("/")).join(provided)
        };
        let Ok(path) = lexical.canonicalize() else {
            add_check(
                &mut checks,
                &format!("{label}: source exists"),
                false,
                json!(lexical.to_string_lossy()),
                "existing regular file",
            );
            continue;
        };
        let regular = std::fs::symlink_metadata(&lexical)
            .map(|metadata| metadata.is_file() && !metadata.file_type().is_symlink())
            .unwrap_or(false);
        add_check(
            &mut checks,
            &format!("{label}: isolated regular file"),
            regular,
            json!(path.to_string_lossy()),
            "regular non-symlink file",
        );
        let outside = !is_within(&path, &repo_root);
        add_check(
            &mut checks,
            &format!("{label}: outside repository"),
            outside,
            json!(path.to_string_lossy()),
            &format!("not below {}", repo_root.to_string_lossy()),
        );
        let unique_path = !resolved_paths.contains(&path);
        add_check(
            &mut checks,
            &format!("{label}: unique source path"),
            unique_path,
            json!(path.to_string_lossy()),
            "one independent path per asset",
        );
        resolved_paths.insert(path.clone());
        let valid_hash = expected_hash
            .map(|hash| regex_is_sha256(hash))
            .unwrap_or(false);
        let actual_hash = if regular { sha256_file(&path).ok() } else { None };
        add_check(
            &mut checks,
            &format!("{label}: raw SHA-256"),
            valid_hash && actual_hash.as_deref() == expected_hash,
            json!({"declared": expected_hash, "actual": actual_hash}),
            "declared lowercase SHA-256 equals the raw file bytes",
        );
        if let Some(expected_size) = raw.get("bytes").and_then(Value::as_u64) {
            let actual_size = if regular { std::fs::metadata(&path).ok().map(|m| m.len()) } else { None };
            add_check(
                &mut checks,
                &format!("{label}: raw byte length"),
                actual_size == Some(expected_size),
                json!({"declared": expected_size, "actual": actual_size}),
                "declared byte length equals the raw file",
            );
        }
        let read_only = manifest
            .get("policy")
            .and_then(Value::as_object)
            .and_then(|policy| policy.get("raw_sources_read_only"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        #[cfg(unix)]
        if read_only && regular {
            use std::os::unix::fs::PermissionsExt;
            let metadata = std::fs::metadata(&path)?;
            let writable = metadata.permissions().mode() & 0o222 != 0;
            add_check(
                &mut checks,
                &format!("{label}: read-only source mode"),
                !writable,
                json!(format!("{:o}", metadata.permissions().mode())),
                "no owner, group, or other write bit",
            );
        }
        if regular && valid_id && valid_hash {
            let mut asset = Map::new();
            asset.insert("id".into(), asset_id.unwrap_or_default().into());
            asset.insert("role".into(), role.clone());
            asset.insert("path".into(), path.to_string_lossy().into_owned().into());
            asset.insert(
                "basename".into(),
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default()
                    .into(),
            );
            asset.insert("sha256".into(), actual_hash.clone().into());
            asset.insert(
                "size_bytes".into(),
                std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0).into(),
            );
            normalized_assets.push(asset);
        }
    }

    let tracked: Vec<PathBuf> = match tracked_files {
        None => git_tracked_files(&repo_root)?,
        Some(paths) => resolve_tracked(&repo_root, paths),
    };

    let policy_leaks = repository_policy_leaks(&repo_root, &tracked, tracked_files.is_none());
    add_check(
        &mut checks,
        "repository: source-agnostic private-media policy",
        policy_leaks.is_empty(),
        serde_json::to_value(&policy_leaks).expect("leak records serialize"),
        "no tracked local/private/output roots, raw media, raw .blend binary, or non-.blend LFS object",
    );

    let mut leaks: Vec<BTreeMap<String, String>> = Vec::new();
    let private_names: HashSet<String> = normalized_assets
        .iter()
        .map(|asset| asset["basename"].as_str().unwrap_or_default().to_lowercase())
        .collect();
    let private_paths: HashSet<Vec<u8>> = normalized_assets
        .iter()
        .map(|asset| asset["path"].as_str().unwrap_or_default().as_bytes().to_vec())
        .collect();
    let private_name_bytes: HashSet<Vec<u8>> = normalized_assets
        .iter()
        .map(|asset| {
            asset["basename"]
                .as_str()
                .unwrap_or_default()
                .to_lowercase()
                .as_bytes()
                .to_vec()
        })
        .collect();
    let private_hashes: HashSet<String> = normalized_assets
        .iter()
        .filter_map(|asset| asset["sha256"].as_str().map(str::to_string))
        .collect();
    let fingerprint_rows: Vec<(String, Vec<u8>)> = normalized_assets
        .iter()
        .filter_map(|asset| {
            let id = asset["id"].as_str()?.to_string();
            let fingerprints = fingerprints(Path::new(asset["path"].as_str()?)).ok()?;
            Some(fingerprints.into_iter().map(move |fragment| (id.clone(), fragment)))
        })
        .flatten()
        .collect();

    for tracked_path in &tracked {
        let relative = if is_within(tracked_path, &repo_root) {
            tracked_path
                .strip_prefix(&repo_root)
                .unwrap_or(tracked_path)
                .to_string_lossy()
                .into_owned()
        } else {
            tracked_path.to_string_lossy().into_owned()
        };
        if private_names
            .iter()
            .any(|name| !name.is_empty() && relative.to_lowercase().contains(name))
        {
            let mut leak = BTreeMap::new();
            leak.insert("tracked_file".to_string(), relative.clone());
            leak.insert(
                "kind".to_string(),
                "private filename in tracked path".to_string(),
            );
            leaks.push(leak);
        }
        let mut payloads: Vec<(&str, Vec<u8>)> = Vec::new();
        if tracked_files.is_none() {
            let index_payload = git_index_payload(&repo_root, tracked_path);
            if !index_payload.is_empty() {
                payloads.push(("Git index", index_payload));
            }
        }
        if std::fs::symlink_metadata(tracked_path)
            .map(|metadata| metadata.is_file() && !metadata.file_type().is_symlink())
            .unwrap_or(false)
        {
            let worktree_payload = std::fs::read(tracked_path).unwrap_or_default();
            if !worktree_payload.is_empty()
                && payloads.iter().all(|(_, payload)| payload != &worktree_payload)
            {
                payloads.push(("working tree", worktree_payload));
            }
        }
        for (location, payload) in payloads {
            let tracked_hash = sha256_hex_bytes(&payload);
            if private_hashes.contains(&tracked_hash) {
                let mut leak = BTreeMap::new();
                leak.insert("tracked_file".to_string(), relative.clone());
                leak.insert(
                    "kind".to_string(),
                    format!("exact private raw-file hash in {location}"),
                );
                leaks.push(leak);
            }
            let lowered: Vec<u8> = payload.iter().map(|byte| byte.to_ascii_lowercase()).collect();
            if private_paths.iter().any(|value| !value.is_empty() && contains(&payload, value)) {
                let mut leak = BTreeMap::new();
                leak.insert("tracked_file".to_string(), relative.clone());
                leak.insert(
                    "kind".to_string(),
                    format!("private absolute path in {location} content"),
                );
                leaks.push(leak);
            }
            if private_name_bytes
                .iter()
                .any(|value| !value.is_empty() && contains(&lowered, value))
            {
                let mut leak = BTreeMap::new();
                leak.insert("tracked_file".to_string(), relative.clone());
                leak.insert(
                    "kind".to_string(),
                    format!("private filename in {location} content"),
                );
                leaks.push(leak);
            }
            for (asset_id, fragment) in &fingerprint_rows {
                if contains(&payload, fragment) {
                    let mut leak = BTreeMap::new();
                    leak.insert("tracked_file".to_string(), relative.clone());
                    leak.insert(
                        "kind".to_string(),
                        format!("raw content fingerprint for {asset_id} in {location}"),
                    );
                    leaks.push(leak);
                    break;
                }
            }
        }
    }

    // Deduplicate records where a complete raw file also matched a fingerprint.
    let unique_leaks: Vec<BTreeMap<String, String>> = leaks
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    add_check(
        &mut checks,
        "repository: no private filename or raw content tracked",
        unique_leaks.is_empty(),
        serde_json::to_value(&unique_leaks).expect("leak records serialize"),
        "no tracked path/content references a private basename or path and no tracked bytes match private content",
    );

    let public_assets: Vec<Value> = normalized_assets
        .iter()
        .map(|asset| {
            let mut public = Map::new();
            for key in ["id", "role", "path", "basename", "sha256", "size_bytes"] {
                if let Some(value) = asset.get(key) {
                    public.insert(key.to_string(), value.clone());
                }
            }
            Value::Object(public)
        })
        .collect();

    let passed = checks.iter().all(|check| check["passed"].as_bool().unwrap_or(false));
    let mut report = Map::new();
    report.insert("schema_version".into(), 1.into());
    report.insert("mode".into(), "manifest_bound".into());
    report.insert("passed".into(), Value::Bool(passed));
    report.insert("repo_root".into(), repo_root.to_string_lossy().into_owned().into());
    report.insert("asset_manifest".into(), manifest_path.to_string_lossy().into_owned().into());
    report.insert("assets".into(), Value::Array(public_assets));
    report.insert("tracked_file_count".into(), tracked.len().into());
    report.insert("checks".into(), Value::Array(checks));
    Ok(Value::Object(report))
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn regex_free_id_check() -> impl Fn(&str) -> bool {
    |value: &str| {
        let bytes = value.as_bytes();
        bytes.len() >= 2
            && bytes.len() <= 64
            && bytes[0].is_ascii_lowercase()
            && bytes
                .iter()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'_')
    }
}

fn regex_is_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}
