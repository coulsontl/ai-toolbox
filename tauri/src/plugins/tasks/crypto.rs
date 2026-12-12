//! AES-256-GCM envelopes for task secrets and notification channels.
//!
//! The key lives in `<app_data>/plugins/task-secrets.key` as 32 random bytes
//! encoded as hex. It is created with `create_new` on first use, so concurrent
//! writers cannot clobber an existing key, and it is never rewritten. The
//! envelope format is `enc:v1:<base64(nonce12 || ciphertext || tag)>`.

use std::fs;
use std::io::Write;
use std::path::Path;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN};
use ring::rand::{SecureRandom, SystemRandom};
use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::plugins::paths::PluginPaths;

const KEY_LEN: usize = 32;
const ENVELOPE_PREFIX: &str = "enc:v1:";

fn decode_key(text: &str) -> Result<Vec<u8>, String> {
    let bytes = hex::decode(text.trim())
        .map_err(|_| "The task secrets key file is not valid hex".to_string())?;
    if bytes.len() != KEY_LEN {
        return Err(format!(
            "The task secrets key file must hold {KEY_LEN} bytes, found {}",
            bytes.len()
        ));
    }
    Ok(bytes)
}

fn new_random_key() -> Result<[u8; KEY_LEN], String> {
    let mut key = [0u8; KEY_LEN];
    SystemRandom::new()
        .fill(&mut key)
        .map_err(|_| "Failed to generate the task secrets key".to_string())?;
    Ok(key)
}

/// Read the key, creating it on first encrypt when `create` is true.
///
/// Decryption never creates a key: a missing key with existing ciphertext is an
/// error, because writing a fresh key would silently make the old secrets
/// undecryptable. An existing but corrupt file is left untouched for the same
/// reason.
fn load_key(paths: &PluginPaths, create: bool) -> Result<Vec<u8>, String> {
    let path = paths.task_secrets_key_path();
    match fs::read_to_string(&path) {
        Ok(existing) => decode_key(&existing),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && create => {
            create_key(&path)?;
            let created = fs::read_to_string(&path).map_err(|error| {
                format!(
                    "Failed to read the task secrets key {}: {error}",
                    path.display()
                )
            })?;
            decode_key(&created)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(format!(
            "The task secrets key {} is missing; saved secrets cannot be decrypted",
            path.display()
        )),
        Err(error) => Err(format!(
            "Failed to read the task secrets key {}: {error}",
            path.display()
        )),
    }
}

fn create_key(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("Failed to create {}: {error}", parent.display()))?;
    }
    let key = new_random_key()?;
    let encoded = hex::encode(key);

    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(path) {
        Ok(mut file) => {
            file.write_all(encoded.as_bytes())
                .and_then(|_| file.sync_all())
                .map_err(|error| {
                    format!(
                        "Failed to write the task secrets key {}: {error}",
                        path.display()
                    )
                })?;
            Ok(())
        }
        // Another writer won the race; its key is the one that must be used.
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(format!(
            "Failed to create the task secrets key {}: {error}",
            path.display()
        )),
    }
}

fn secret_key(paths: &PluginPaths, create: bool) -> Result<LessSafeKey, String> {
    let bytes = load_key(paths, create)?;
    let unbound = UnboundKey::new(&AES_256_GCM, &bytes)
        .map_err(|_| "Failed to initialize the task secret cipher".to_string())?;
    Ok(LessSafeKey::new(unbound))
}

/// Encrypt arbitrary bytes into an `enc:v1:` envelope.
pub fn seal_bytes(paths: &PluginPaths, plain: &[u8]) -> Result<String, String> {
    let key = secret_key(paths, true)?;
    let mut nonce_bytes = [0u8; NONCE_LEN];
    SystemRandom::new()
        .fill(&mut nonce_bytes)
        .map_err(|_| "Failed to generate a task secret nonce".to_string())?;
    let nonce = Nonce::assume_unique_for_key(nonce_bytes);
    let mut payload = plain.to_vec();
    key.seal_in_place_append_tag(nonce, Aad::empty(), &mut payload)
        .map_err(|_| "Failed to encrypt task secrets".to_string())?;

    let mut envelope = Vec::with_capacity(NONCE_LEN + payload.len());
    envelope.extend_from_slice(&nonce_bytes);
    envelope.extend_from_slice(&payload);
    Ok(format!("{ENVELOPE_PREFIX}{}", BASE64.encode(envelope)))
}

/// Decrypt an `enc:v1:` envelope.
pub fn open_bytes(paths: &PluginPaths, envelope: &str) -> Result<Vec<u8>, String> {
    let encoded = envelope
        .trim()
        .strip_prefix(ENVELOPE_PREFIX)
        .ok_or_else(|| "Unsupported task secret envelope".to_string())?;
    let payload = BASE64
        .decode(encoded)
        .map_err(|_| "The task secret envelope is not valid base64".to_string())?;
    if payload.len() < NONCE_LEN + AES_256_GCM.tag_len() {
        return Err("The task secret envelope is truncated".to_string());
    }
    let (nonce_bytes, ciphertext) = payload.split_at(NONCE_LEN);
    let nonce = Nonce::try_assume_unique_for_key(nonce_bytes)
        .map_err(|_| "The task secret envelope has an invalid nonce".to_string())?;
    let key = secret_key(paths, false)?;
    let mut in_out = ciphertext.to_vec();
    let plain = key
        .open_in_place(nonce, Aad::empty(), &mut in_out)
        .map_err(|_| "Failed to decrypt task secrets".to_string())?;
    Ok(plain.to_vec())
}

/// Seal a JSON-serializable value.
pub fn seal_json<T: Serialize>(paths: &PluginPaths, value: &T) -> Result<String, String> {
    let plain = serde_json::to_vec(value)
        .map_err(|error| format!("Failed to encode task secrets: {error}"))?;
    seal_bytes(paths, &plain)
}

/// Open a JSON value from an envelope.
pub fn open_json<T: DeserializeOwned>(paths: &PluginPaths, envelope: &str) -> Result<T, String> {
    let plain = open_bytes(paths, envelope)?;
    serde_json::from_slice(&plain)
        .map_err(|error| format!("Failed to decode task secrets: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn envelope_roundtrip_and_random_nonces() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());

        let first = seal_bytes(&paths, b"hello secret").unwrap();
        let second = seal_bytes(&paths, b"hello secret").unwrap();
        assert!(first.starts_with(ENVELOPE_PREFIX));
        assert_ne!(first, second, "each seal must use a fresh nonce");
        assert_eq!(open_bytes(&paths, &first).unwrap(), b"hello secret");
        assert_eq!(open_bytes(&paths, &second).unwrap(), b"hello secret");
        assert!(open_bytes(&paths, "plain-text").is_err());
        assert!(open_bytes(&paths, "enc:v1:not-base64!").is_err());
    }

    #[test]
    fn json_roundtrip() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let mut map = BTreeMap::new();
        map.insert("token".to_string(), "sk-demo".to_string());
        map.insert("empty".to_string(), String::new());

        let sealed = seal_json(&paths, &map).unwrap();
        let opened: BTreeMap<String, String> = open_json(&paths, &sealed).unwrap();
        assert_eq!(opened, map);
    }

    #[test]
    fn the_key_file_is_created_once_and_never_overwritten() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        seal_bytes(&paths, b"first").unwrap();
        let key_path = paths.task_secrets_key_path();
        let original = fs::read_to_string(&key_path).unwrap();
        assert_eq!(original.trim().len(), 64);

        seal_bytes(&paths, b"second").unwrap();
        assert_eq!(fs::read_to_string(&key_path).unwrap(), original);
    }

    #[test]
    fn decryption_never_creates_a_missing_key() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let envelope = "enc:v1:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        assert!(open_bytes(&paths, envelope).is_err());
        assert!(!paths.task_secrets_key_path().exists());
    }

    #[test]
    fn a_corrupt_key_file_is_reported_and_left_untouched() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let key_path = paths.task_secrets_key_path();
        fs::create_dir_all(key_path.parent().unwrap()).unwrap();
        fs::write(&key_path, "not-a-key").unwrap();

        assert!(seal_bytes(&paths, b"secret").is_err());
        assert_eq!(fs::read_to_string(&key_path).unwrap(), "not-a-key");
    }

    #[cfg(unix)]
    #[test]
    fn the_key_file_is_private_on_unix() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        seal_bytes(&paths, b"secret").unwrap();
        let mode = fs::metadata(paths.task_secrets_key_path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
