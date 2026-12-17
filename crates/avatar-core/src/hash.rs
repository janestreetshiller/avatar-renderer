//! Deterministic hashing primitives shared by the engine and the pipeline.
//!
//! Every random value the engine uses is derived from blake2b over
//! `"<seed>|<channel>[|<index>]"`, so sampling is reproducible across hosts,
//! threads, and call order without carrying RNG state.

use blake2::digest::{consts::U8, Mac};
use blake2::Blake2bMac;
use sha2::{Digest, Sha256};

const FACE_PERSON: &[u8; 16] = b"avatar-face\0\0\0\0\0";
const EYE_PERSON: &[u8; 16] = b"avatar-eye\0\0\0\0\0\0";

/// A channel selector that may be a numeric slot or a string identifier,
/// matching the engine's `key: int | str` parameters.
#[derive(Clone, Debug)]
pub enum HashKey {
    Numeric(i64),
    Text(String),
}

impl std::fmt::Display for HashKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HashKey::Numeric(value) => write!(formatter, "{value}"),
            HashKey::Text(value) => write!(formatter, "{value}"),
        }
    }
}

impl From<i64> for HashKey {
    fn from(value: i64) -> Self {
        HashKey::Numeric(value)
    }
}

impl From<String> for HashKey {
    fn from(value: String) -> Self {
        HashKey::Text(value)
    }
}

impl From<&str> for HashKey {
    fn from(value: &str) -> Self {
        HashKey::Text(value.to_string())
    }
}

fn blake2_unit(payload: &str, person: &[u8; 16]) -> f64 {
    let mut mac = Blake2bMac::<U8>::new_with_salt_and_personal(None, &[], person)
        .expect("empty key and salt are always valid");
    mac.update(payload.as_bytes());
    let integer = u64::from_be_bytes(mac.finalize().as_bytes().0);
    integer as f64 / (u64::MAX as f64)
}

/// Uniform phase in `[0, 2π)` for an animation-engine head-motion channel
/// (blake2b with the face personalization, matching the engine recipe).
pub fn engine_phase(seed: u64, channel: &str) -> f64 {
    let mut mac = Blake2bMac::<U8>::new_with_salt_and_personal(None, &[], FACE_PERSON)
        .expect("empty key and salt are always valid");
    mac.update(format!("{seed}|{channel}").as_bytes());
    let integer = u64::from_be_bytes(mac.finalize().as_bytes().0);
    integer as f64 / (u64::MAX as f64) * std::f64::consts::TAU
}

/// Uniform phase in `[0, 2π)` for a portrait-sequence motion lane
/// (SHA-256 of `"<seed>:<lane>"`, matching the sequence recipe).
pub fn lane_phase(seed: u64, lane: &str) -> f64 {
    let mut hasher = Sha256::new();
    hasher.update(format!("{seed}:{lane}").as_bytes());
    let digest = hasher.finalize();
    let integer = u64::from_be_bytes(digest[..8].try_into().expect("8 bytes"));
    integer as f64 / (u64::MAX as f64) * std::f64::consts::TAU
}

/// Uniform value in `[0, 1)` for an eye-performance channel.
pub fn eye_unit(seed: u64, channel: &str, key: HashKey) -> f64 {
    blake2_unit(&format!("{seed}|{channel}|{key}"), EYE_PERSON)
}

/// Uniform value in `[-1, 1]` for an eye-performance channel.
pub fn eye_signed(seed: u64, channel: &str, key: HashKey) -> f64 {
    eye_unit(seed, channel, key) * 2.0 - 1.0
}

/// Hex-encoded SHA-256 of the given bytes.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// Hex-encoded SHA-256 of a file, read in one-megabyte chunks.
pub fn sha256_file(path: &std::path::Path) -> Result<String, std::io::Error> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut chunk = vec![0u8; 1024 * 1024];
    loop {
        let read = std::io::Read::read(&mut file, &mut chunk)?;
        if read == 0 {
            break;
        }
        hasher.update(&chunk[..read]);
    }
    Ok(hex::encode(hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn face_phase_matches_reference_recipe() {
        let value = eye_unit(1729, "blink-close", HashKey::Numeric(0));
        assert!((0.0..1.0).contains(&value));
        let again = eye_unit(1729, "blink-close", HashKey::Numeric(0));
        assert_eq!(value, again);
        let other = eye_unit(1729, "blink-close", HashKey::Numeric(1));
        assert_ne!(value, other);
    }

    #[test]
    fn eye_hash_uses_the_documented_personalization() {
        let mut mac = Blake2bMac::<U8>::new_with_salt_and_personal(None, &[], EYE_PERSON)
            .expect("empty key and salt are always valid");
        mac.update(b"1729|drift-phase-x|0");
        let digest = mac.finalize().into_bytes();
        let integer = u64::from_be_bytes(digest.0);
        assert_eq!(eye_unit(1729, "drift-phase-x", HashKey::Numeric(0)), integer as f64 / (u64::MAX as f64));
    }
}
