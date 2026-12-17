//! Loading and validating an isolated, immutable character package.
//!
//! Committed character packages contain only public rig and registration
//! metadata. Private media is named by character-scoped opaque IDs and is
//! resolved later by the machine-local asset registry. This module never
//! accepts a private path or a source hash in committed package JSON.

use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::canonical;

/// Errors raised when a package violates its structure or isolation contract.
#[derive(Debug)]
pub enum CharacterPackageError {
    Io(std::io::Error),
    Invalid(String),
}

impl std::fmt::Display for CharacterPackageError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CharacterPackageError::Io(error) => write!(formatter, "{error}"),
            CharacterPackageError::Invalid(message) => write!(formatter, "{message}"),
        }
    }
}

impl std::error::Error for CharacterPackageError {}

impl From<std::io::Error> for CharacterPackageError {
    fn from(error: std::io::Error) -> Self {
        CharacterPackageError::Io(error)
    }
}

fn invalid<T>(message: impl Into<String>) -> Result<T, CharacterPackageError> {
    Err(CharacterPackageError::Invalid(message.into()))
}

const CHARACTER_ID_PATTERN: &'static str = r"^[a-z][a-z0-9_-]{1,47}$";
const ASSET_ID_PATTERN: &'static str =
    r"^charasset:(?P<owner>[a-z][a-z0-9_-]{1,47}):(?P<token>[a-z][a-z0-9_]{1,63})$";
const ASSET_ROLE_PATTERN: &'static str = r"^[a-z][a-z0-9_]{1,63}$";
const PACKAGE_VERSION_PATTERN: &'static str = r"^[0-9]+\.[0-9]+\.[0-9]+$";
const FULL_HASH_PATTERN: &'static str = r"^[0-9a-fA-F]{64}$";
const WINDOWS_ABSOLUTE_PATTERN: &'static str = r"^[A-Za-z]:[\\/]";

const REQUIRED_DOCUMENTS: [&str; 3] = ["registration", "rig", "animation"];
const SENSITIVE_PATH_KEYS: [&str; 6] = [
    "absolute_path",
    "asset_path",
    "file_path",
    "mount_path",
    "private_path",
    "source_path",
];
const MAX_JSON_BYTES: usize = 1024 * 1024;

struct Patterns {
    character_id: regex::Regex,
    asset_id: regex::Regex,
    asset_role: regex::Regex,
    package_version: regex::Regex,
    full_hash: regex::Regex,
    windows_absolute: regex::Regex,
}

fn patterns() -> &'static Patterns {
    static PATTERNS: std::sync::OnceLock<Patterns> = std::sync::OnceLock::new();
    PATTERNS.get_or_init(|| Patterns {
        character_id: regex::Regex::new(CHARACTER_ID_PATTERN).expect("valid character id pattern"),
        asset_id: regex::Regex::new(ASSET_ID_PATTERN).expect("valid asset id pattern"),
        asset_role: regex::Regex::new(ASSET_ROLE_PATTERN).expect("valid asset role pattern"),
        package_version: regex::Regex::new(PACKAGE_VERSION_PATTERN)
            .expect("valid package version pattern"),
        full_hash: regex::Regex::new(FULL_HASH_PATTERN).expect("valid full hash pattern"),
        windows_absolute: regex::Regex::new(WINDOWS_ABSOLUTE_PATTERN)
            .expect("valid windows absolute pattern"),
    })
}

/// Validate a character identifier against the package contract.
pub fn validate_character_id(value: &str) -> Result<&str, CharacterPackageError> {
    if patterns().character_id.is_match(value) {
        return Ok(value);
    }
    invalid("character_id must match ^[a-z][a-z0-9_-]{1,47}$")
}

fn is_within(path: &Path, directory: &Path) -> bool {
    path.starts_with(directory)
}

fn read_json_object(path: &Path, label: &str) -> Result<Value, CharacterPackageError> {
    let metadata = std::fs::metadata(path)
        .map_err(|error| CharacterPackageError::Io(error))?;
    if metadata.len() as usize > MAX_JSON_BYTES {
        return invalid(format!("{label} exceeds the 1 MiB metadata limit"));
    }
    let text = std::fs::read_to_string(path)
        .map_err(|error| CharacterPackageError::Io(error))?;
    let payload: Value = serde_json::from_str(&text)
        .map_err(|error| CharacterPackageError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, error)))?;
    if !payload.is_object() {
        return invalid(format!("{label} must contain a JSON object"));
    }
    Ok(payload)
}

fn safe_relative_path(
    value: &Value,
    label: &str,
    expected_root: Option<&str>,
) -> Result<PathBuf, CharacterPackageError> {
    let value = value
        .as_str()
        .filter(|candidate| !candidate.is_empty())
        .ok_or_else(|| {
            CharacterPackageError::Invalid(format!("{label} must be a non-empty relative path"))
        })?;
    if value.contains('\\')
        || value.starts_with('/')
        || value.starts_with("~/")
        || patterns().windows_absolute.is_match(value)
    {
        return invalid(format!(
            "{label} must not be an absolute or platform-specific path"
        ));
    }
    let parts: Vec<&str> = value.split('/').collect();
    if parts.iter().any(|part| part.is_empty() || *part == "." || *part == "..") {
        return invalid(format!("{label} contains an unsafe path segment"));
    }
    if let Some(expected_root) = expected_root {
        if parts.first() != Some(&expected_root) {
            return invalid(format!("{label} must be below {expected_root}/"));
        }
    }
    Ok(PathBuf::from(value))
}

fn resolve_existing_metadata(
    package_root: &Path,
    relative: &Path,
    label: &str,
) -> Result<PathBuf, CharacterPackageError> {
    let mut current = package_root.to_path_buf();
    for part in relative.components() {
        current = current.join(part);
        if current.symlink_metadata().map_err(|error| CharacterPackageError::Io(error))?.file_type().is_symlink() {
            return invalid(format!("{label} must not traverse a symbolic link"));
        }
    }
    let resolved = std::fs::canonicalize(&current)
        .map_err(|error| CharacterPackageError::Io(error))?;
    if !is_within(&resolved, package_root) {
        return invalid(format!("{label} escapes its character package"));
    }
    if !resolved.is_file() {
        return invalid(format!("{label} must resolve to a regular file"));
    }
    if resolved.extension().and_then(|extension| extension.to_str())
        != Some("json")
    {
        return invalid(format!("{label} must resolve to JSON metadata"));
    }
    Ok(resolved)
}

fn reject_sensitive_literals(
    payload: &Value,
    label: &str,
    allow_relative_paths: bool,
) -> Result<(), CharacterPackageError> {
    match payload {
        Value::Object(map) => {
            for (child_key, child_value) in map {
                let lowered = child_key.to_lowercase();
                if SENSITIVE_PATH_KEYS.contains(&lowered.as_str()) || lowered.ends_with("sha256") {
                    return invalid(format!(
                        "{label} contains forbidden private field {child_key:?}"
                    ));
                }
                reject_sensitive_literals(child_value, label, allow_relative_paths)?;
            }
            Ok(())
        }
        Value::Array(items) => {
            for item in items {
                reject_sensitive_literals(item, label, allow_relative_paths)?;
            }
            Ok(())
        }
        Value::String(text) => {
            if patterns().full_hash.is_match(text) {
                return invalid(format!("{label} contains a committed full hash"));
            }
            if text.starts_with('/')
                || text.starts_with("~/")
                || text.starts_with('\\')
                || patterns().windows_absolute.is_match(text)
            {
                return invalid(format!("{label} contains a committed absolute path"));
            }
            if !allow_relative_paths
                && (text.contains('/') || text.contains('\\') || text == "." || text == "..")
            {
                return invalid(format!("{label} contains an unapproved path-like literal"));
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn validate_asset_id(
    value: &Value,
    character_id: &str,
    label: &str,
) -> Result<String, CharacterPackageError> {
    let text = value
        .as_str()
        .ok_or_else(|| {
            CharacterPackageError::Invalid(format!("{label} must be an opaque asset ID string"))
        })?;
    let captures = patterns()
        .asset_id
        .captures(text)
        .ok_or_else(|| {
            CharacterPackageError::Invalid(format!(
                "{label} must use charasset:<character_id>:<opaque_token> syntax"
            ))
        })?;
    let owner = captures.name("owner").map(|owner| owner.as_str()).unwrap_or("");
    if owner != character_id {
        return invalid(format!(
            "{label} belongs to character {owner:?}, not {character_id:?}"
        ));
    }
    Ok(text.to_string())
}

fn collect_document_asset_ids(
    payload: &Value,
    character_id: &str,
    label: &str,
    found: &mut Vec<String>,
) -> Result<(), CharacterPackageError> {
    match payload {
        Value::Object(map) => {
            for (key, value) in map {
                let owned = key == "asset_id" || key.ends_with("_asset_id");
                let owned_list = key == "asset_ids" || key.ends_with("_asset_ids");
                if owned {
                    found.push(validate_asset_id(
                        value,
                        character_id,
                        &format!("{label}.{key}"),
                    )?);
                } else if owned_list {
                    let items = value.as_array().ok_or_else(|| {
                        CharacterPackageError::Invalid(format!(
                            "{label}.{key} must be a non-empty asset ID array"
                        ))
                    })?;
                    if items.is_empty() {
                        return invalid(format!(
                            "{label}.{key} must be a non-empty asset ID array"
                        ));
                    }
                    for (index, item) in items.iter().enumerate() {
                        found.push(validate_asset_id(
                            item,
                            character_id,
                            &format!("{label}.{key}[{index}]"),
                        )?);
                    }
                } else {
                    collect_document_asset_ids(
                        value,
                        character_id,
                        &format!("{label}.{key}"),
                        found,
                    )?;
                }
            }
            Ok(())
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                collect_document_asset_ids(
                    item,
                    character_id,
                    &format!("{label}[{index}]"),
                    found,
                )?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn canonical_package_hash(manifest: &Value, documents: &BTreeMap<&str, Value>) -> String {
    let mut payload = serde_json::Map::new();
    payload.insert("manifest".to_string(), manifest.clone());
    payload.insert(
        "documents".to_string(),
        Value::Object(
            documents
                .iter()
                .map(|(name, document)| ((*name).to_string(), document.clone()))
                .collect(),
        ),
    );
    canonical::canonical_sha256(&Value::Object(payload))
}

/// A validated package whose returned metadata is immutable.
#[derive(Debug, Clone)]
pub struct CharacterPackage {
    character_id: String,
    package_root: PathBuf,
    manifest: Value,
    package_hash: String,
    render_output_directory: PathBuf,
    documents: BTreeMap<&'static str, Value>,
}

impl CharacterPackage {
    pub fn character_id(&self) -> &str {
        &self.character_id
    }

    pub fn package_root(&self) -> &Path {
        &self.package_root
    }

    pub fn manifest(&self) -> &Value {
        &self.manifest
    }

    pub fn package_hash(&self) -> &str {
        &self.package_hash
    }

    pub fn render_output_directory(&self) -> &Path {
        &self.render_output_directory
    }

    pub fn registration(&self) -> &Value {
        &self.documents["registration"]
    }

    pub fn rig(&self) -> &Value {
        &self.documents["rig"]
    }

    pub fn animation(&self) -> &Value {
        &self.documents["animation"]
    }
}

/// Load one direct child of `characters_root` and prove its isolation.
pub fn load_character_package(
    characters_root: &Path,
    character_id: &str,
) -> Result<CharacterPackage, CharacterPackageError> {
    validate_character_id(character_id)?;
    let root = std::fs::canonicalize(characters_root)
        .map_err(|error| CharacterPackageError::Io(error))?;
    if !root.is_dir() {
        return invalid("Characters root must be a directory");
    }

    let package_entry = root.join(character_id);
    if package_entry.symlink_metadata().map_err(|error| CharacterPackageError::Io(error))?.file_type().is_symlink() {
        return invalid("Character package root must not be a symbolic link");
    }
    let package_root = std::fs::canonicalize(&package_entry)
        .map_err(|error| CharacterPackageError::Io(error))?;
    if !package_root.is_dir() || package_root.parent() != Some(root.as_path()) {
        return invalid(
            "Character package must be a direct directory below characters_root",
        );
    }

    let manifest_entry = package_root.join("character.json");
    if manifest_entry.symlink_metadata().map_err(|error| CharacterPackageError::Io(error))?.file_type().is_symlink() {
        return invalid("character.json must not be a symbolic link");
    }
    let manifest_path =
        resolve_existing_metadata(&package_root, Path::new("character.json"), "character.json")?;
    let manifest = read_json_object(&manifest_path, "character.json")?;
    reject_sensitive_literals(&manifest, "character.json", true)?;

    let expected_manifest_keys = [
        "$schema",
        "schema_version",
        "character_id",
        "display_name",
        "package_version",
        "assets",
        "documents",
        "runtime",
    ];
    let manifest_object = manifest.as_object().expect("checked above");
    if manifest_object.len() != expected_manifest_keys.len()
        || !expected_manifest_keys.iter().all(|key| manifest_object.contains_key(*key))
    {
        return invalid(
            "character.json fields do not match the version-1 package contract",
        );
    }
    if manifest["$schema"] != "../../schemas/character.schema.json" {
        return invalid("character.json must reference the repository character schema");
    }
    if manifest["schema_version"] != "1.0" {
        return invalid("character.json schema_version must be '1.0'");
    }
    if manifest["character_id"] != *character_id {
        return invalid("character.json character_id must match its directory name");
    }
    let display_name = manifest["display_name"].as_str();
    if display_name.filter(|name| !name.trim().is_empty()).is_none() {
        return invalid("character.json display_name must be a non-empty string");
    }
    if !manifest["package_version"]
        .as_str()
        .map(|version| patterns().package_version.is_match(version))
        .unwrap_or(false)
    {
        return invalid("character.json package_version must be semantic x.y.z");
    }

    let assets = manifest["assets"].as_object().filter(|assets| !assets.is_empty());
    let Some(assets) = assets else {
        return invalid("character.json assets must be a non-empty object");
    };
    let mut declared_asset_ids: Vec<String> = Vec::new();
    for (role, asset_id) in assets {
        if !patterns().asset_role.is_match(role) {
            return invalid(format!("Invalid asset role {role:?}"));
        }
        let validated = validate_asset_id(asset_id, character_id, &format!("assets.{role}"))?;
        if declared_asset_ids.contains(&validated) {
            return invalid(
                "Each declared asset role must use a unique opaque asset ID",
            );
        }
        declared_asset_ids.push(validated);
    }

    let document_refs = manifest["documents"].as_object();
    let valid_documents = document_refs
        .map(|refs| {
            refs.len() == REQUIRED_DOCUMENTS.len()
                && REQUIRED_DOCUMENTS.iter().all(|name| refs.contains_key(*name))
        })
        .unwrap_or(false);
    if !valid_documents {
        return invalid(
            "character.json documents must contain exactly registration, rig, and animation",
        );
    }

    let mut documents: BTreeMap<&'static str, Value> = BTreeMap::new();
    let mut referenced_asset_ids: Vec<String> = Vec::new();
    for document_type in REQUIRED_DOCUMENTS {
        let relative = safe_relative_path(
            &manifest["documents"][document_type],
            &format!("documents.{document_type}"),
            Some(document_type),
        )?;
        let path = resolve_existing_metadata(
            &package_root,
            &relative,
            &format!("documents.{document_type}"),
        )?;
        let payload = read_json_object(&path, &format!("{document_type} metadata"))?;
        reject_sensitive_literals(&payload, &format!("{document_type} metadata"), false)?;
        if payload["schema_version"] != "1.0" {
            return invalid(format!(
                "{document_type} metadata schema_version must be '1.0'"
            ));
        }
        if payload["metadata_type"] != document_type {
            return invalid(format!(
                "{document_type} metadata_type does not match its document role"
            ));
        }
        if payload["character_id"] != *character_id {
            return invalid(format!("{document_type} metadata belongs to another character"));
        }
        collect_document_asset_ids(
            &payload,
            character_id,
            &format!("{document_type} metadata"),
            &mut referenced_asset_ids,
        )?;
        documents.insert(document_type, payload);
    }

    let mut undeclared: Vec<String> = referenced_asset_ids
        .iter()
        .filter(|asset_id| !declared_asset_ids.contains(asset_id))
        .cloned()
        .collect();
    undeclared.sort();
    if !undeclared.is_empty() {
        return invalid(format!(
            "Character metadata references undeclared opaque asset IDs: {}",
            undeclared.join(", ")
        ));
    }

    let runtime = manifest["runtime"].as_object();
    let valid_runtime = runtime
        .map(|runtime| runtime.len() == 1 && runtime.contains_key("render_output_directory"))
        .unwrap_or(false);
    if !valid_runtime {
        return invalid(
            "character.json runtime must declare only render_output_directory",
        );
    }
    let output_relative = safe_relative_path(
        &manifest["runtime"]["render_output_directory"],
        "runtime.render_output_directory",
        None,
    )?;
    let components: Vec<_> = output_relative.components().collect();
    if components.len() != 1
        || output_relative.file_name().and_then(|name| name.to_str()) != Some("outputs")
    {
        return invalid(
            "Each character render_output_directory must be its own outputs/ leaf",
        );
    }
    let output_entry = package_root.join(&output_relative);
    if output_entry.symlink_metadata().map_err(|error| CharacterPackageError::Io(error))?.file_type().is_symlink() {
        return invalid("render_output_directory must not be a symbolic link");
    }
    let output_resolved = std::fs::canonicalize(&output_entry)
        .unwrap_or_else(|_| output_entry.clone());
    if !is_within(&output_resolved, &package_root) {
        return invalid("render_output_directory escapes its character package");
    }

    let package_hash = canonical_package_hash(&manifest, &documents);
    Ok(CharacterPackage {
        character_id: character_id.to_string(),
        package_root,
        manifest,
        package_hash,
        render_output_directory: output_resolved,
        documents,
    })
}

/// Discover and validate every non-hidden direct package directory.
pub fn discover_character_packages(
    characters_root: &Path,
) -> Result<BTreeMap<String, CharacterPackage>, CharacterPackageError> {
    let root = std::fs::canonicalize(characters_root)
        .map_err(|error| CharacterPackageError::Io(error))?;
    if !root.is_dir() {
        return invalid("Characters root must be a directory");
    }
    let mut discovered = BTreeMap::new();
    let mut entries: Vec<PathBuf> = std::fs::read_dir(&root)
        .map_err(|error| CharacterPackageError::Io(error))?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.is_dir() && !path.file_name().and_then(|name| name.to_str()).map(|name| name.starts_with('.')).unwrap_or(false))
        .collect();
    entries.sort();
    for entry in entries {
        let name = entry.file_name().and_then(|name| name.to_str()).ok_or_else(|| {
            CharacterPackageError::Invalid("Character directory names must be UTF-8".to_string())
        })?;
        let character_id = validate_character_id(name)?.to_string();
        discovered.insert(character_id.clone(), load_character_package(&root, &character_id)?);
    }
    Ok(discovered)
}

