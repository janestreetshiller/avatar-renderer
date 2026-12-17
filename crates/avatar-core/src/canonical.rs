//! Canonical JSON encoding used by every integrity hash in this project.
//!
//! A payload is hashed as compact JSON with object keys sorted recursively.
//! The same encoding is used by timeline self-checks, character-package
//! binding, and manifest controls hashes, so a hash proves exactly one
//! semantic payload regardless of how the source file was formatted.

use sha2::{Digest, Sha256};
use serde_json::Value;

/// Compact canonical encoding of a JSON value: keys sorted, no whitespace.
pub fn canonical_json(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .into_iter()
                .map(|key| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(key).expect("map keys are valid strings"),
                        canonical_json(&map[key])
                    )
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(canonical_json).collect();
            format!("[{}]", parts.join(","))
        }
        other => serde_json::to_string(other).expect("JSON values always serialize"),
    }
}

/// Canonical encoding with one top-level key removed.
pub fn canonical_json_without_key(value: &Value, excluded: &str) -> String {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().filter(|key| *key != excluded).collect();
            keys.sort();
            let parts: Vec<String> = keys
                .into_iter()
                .map(|key| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(key).expect("map keys are valid strings"),
                        canonical_json(&map[key])
                    )
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        other => canonical_json(other),
    }
}

/// Hex SHA-256 of the canonical encoding of a value.
pub fn canonical_sha256(value: &Value) -> String {
    let mut hasher = Sha256::new();
    hasher.update(canonical_json(value).as_bytes());
    hex::encode(hasher.finalize())
}

/// Hex SHA-256 of the canonical encoding of a value with one top-level key
/// removed before hashing.
pub fn canonical_sha256_without_key(value: &Value, excluded: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(canonical_json_without_key(value, excluded).as_bytes());
    hex::encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn object_keys_are_sorted_recursively() {
        let value = json!({"b": {"d": 2, "c": [3, {"f": 1, "e": 2}]}, "a": 1});
        assert_eq!(canonical_json(&value), r#"{"a":1,"b":{"c":[3,{"e":2,"f":1}],"d":2}}"#);
    }

    #[test]
    fn excluded_keys_leave_the_hash() {
        let value = json!({"keep": 1, "drop": 2});
        assert_eq!(
            canonical_sha256_without_key(&value, "drop"),
            canonical_sha256(&json!({"keep": 1}))
        );
    }

    #[test]
    fn formatting_proves_content_not_layout() {
        let pretty = serde_json::from_str::<Value>(r#"{ "a" : 1 , "b" : [ ] }"#).unwrap();
        let compact = serde_json::from_str::<Value>(r#"{"a":1,"b":[]}"#).unwrap();
        assert_eq!(canonical_sha256(&pretty), canonical_sha256(&compact));
    }
}
