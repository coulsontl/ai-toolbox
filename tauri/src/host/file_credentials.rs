//! Encrypted file-backed credential store for headless hosts.
//!
//! Desktop builds keep using the OS keyring. Headless deployments usually have
//! no keyring daemon, so credentials are stored as a single AES-256-GCM
//! envelope in `<data_dir>/plugins/keys/credentials.enc`.
//!
//! Master key resolution:
//! 1. `AI_TOOLBOX_MASTER_KEY`, encoded as 64 hex characters or base64 for 32
//!    bytes. An invalid value fails closed and never falls back to the file.
//! 2. `<data_dir>/plugins/keys/master.key`, created on first write with
//!    `create_new` as 32 random bytes (`0600` on Unix).
//!
//! Reads never create a master key: if ciphertext exists but the key is
//! missing, decryption fails instead of silently writing a new key that would
//! make the old credentials unreadable.
//!
//! File format: magic bytes `AITBCR01`, 12-byte nonce, then ciphertext with the
//! 16-byte GCM tag appended. The plaintext is a JSON object of `key -> secret`
//! strings; the magic bytes are authenticated as AAD.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN};
use ring::rand::{SecureRandom, SystemRandom};

const MASTER_KEY_ENV: &str = "AI_TOOLBOX_MASTER_KEY";
const MASTER_KEY_LEN: usize = 32;
const FILE_MAGIC: &[u8; 8] = b"AITBCR01";
const FILE_AAD: &[u8] = b"ai-toolbox.credentials.v1";

/// Serializes process-local read-modify-write cycles on the credential store
/// so concurrent `set`/`delete` calls cannot lose each other's updates.
static STORE_LOCK: Mutex<()> = Mutex::new(());

fn lock_store() -> MutexGuard<'static, ()> {
    STORE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Persistent encrypted `key -> secret` store rooted at an app data directory.
#[derive(Debug, Clone)]
pub struct FileCredentialStore {
    data_dir: PathBuf,
    env_master_key: Option<String>,
}

impl FileCredentialStore {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self::with_env_master_key(data_dir, std::env::var(MASTER_KEY_ENV).ok())
    }

    fn with_env_master_key(data_dir: impl Into<PathBuf>, env_master_key: Option<String>) -> Self {
        let env_master_key = env_master_key
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        Self {
            data_dir: data_dir.into(),
            env_master_key,
        }
    }

    fn keys_dir(&self) -> PathBuf {
        self.data_dir.join("plugins").join("keys")
    }

    pub fn credentials_path(&self) -> PathBuf {
        self.keys_dir().join("credentials.enc")
    }

    pub fn master_key_path(&self) -> PathBuf {
        self.keys_dir().join("master.key")
    }

    /// Read a secret. Returns `Ok(None)` when the store or key does not exist.
    pub fn get(&self, key: &str) -> Result<Option<String>, String> {
        let Some(credentials) = self.read_credentials()? else {
            return Ok(None);
        };
        Ok(credentials.get(key).cloned())
    }

    /// Insert or replace a secret and persist the encrypted store atomically.
    pub fn set(&self, key: &str, secret: &str) -> Result<(), String> {
        let _guard = lock_store();
        let mut credentials = self.read_credentials()?.unwrap_or_default();
        credentials.insert(key.to_string(), secret.to_string());
        self.write_credentials(&credentials)
    }

    /// Remove a secret. Missing store or key is a no-op.
    pub fn delete(&self, key: &str) -> Result<(), String> {
        let _guard = lock_store();
        let Some(mut credentials) = self.read_credentials()? else {
            return Ok(());
        };
        if credentials.remove(key).is_none() {
            return Ok(());
        }
        self.write_credentials(&credentials)
    }

    fn read_credentials(&self) -> Result<Option<BTreeMap<String, String>>, String> {
        let path = self.credentials_path();
        match fs::read(&path) {
            Ok(envelope) => self.decrypt_credentials(&envelope).map(Some),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(format!(
                "Failed to read credential store {}: {error}",
                path.display()
            )),
        }
    }

    fn write_credentials(&self, credentials: &BTreeMap<String, String>) -> Result<(), String> {
        let envelope = self.encrypt_credentials(credentials)?;
        write_private_atomic(&self.credentials_path(), &envelope)
    }

    fn encrypt_credentials(
        &self,
        credentials: &BTreeMap<String, String>,
    ) -> Result<Vec<u8>, String> {
        let key_bytes = self.master_key_bytes(true)?;
        let key = cipher_from_key(&key_bytes)?;
        let plaintext = serde_json::to_vec(credentials)
            .map_err(|error| format!("Failed to encode credentials: {error}"))?;
        let mut nonce_bytes = [0u8; NONCE_LEN];
        SystemRandom::new()
            .fill(&mut nonce_bytes)
            .map_err(|_| "Failed to generate credential nonce".to_string())?;
        let nonce = Nonce::assume_unique_for_key(nonce_bytes);
        let mut ciphertext = plaintext;
        key.seal_in_place_append_tag(nonce, Aad::from(FILE_AAD), &mut ciphertext)
            .map_err(|_| "Failed to encrypt credentials".to_string())?;

        let mut envelope = Vec::with_capacity(FILE_MAGIC.len() + NONCE_LEN + ciphertext.len());
        envelope.extend_from_slice(FILE_MAGIC);
        envelope.extend_from_slice(&nonce_bytes);
        envelope.extend_from_slice(&ciphertext);
        Ok(envelope)
    }

    fn decrypt_credentials(&self, envelope: &[u8]) -> Result<BTreeMap<String, String>, String> {
        let minimum_len = FILE_MAGIC.len() + NONCE_LEN + AES_256_GCM.tag_len();
        if envelope.len() < minimum_len {
            return Err("Credential store file is truncated or corrupted".to_string());
        }
        if &envelope[..FILE_MAGIC.len()] != FILE_MAGIC {
            return Err(
                "Credential store file has an unsupported format or is corrupted".to_string(),
            );
        }

        let ciphertext_start = FILE_MAGIC.len() + NONCE_LEN;
        let mut nonce_bytes = [0u8; NONCE_LEN];
        nonce_bytes.copy_from_slice(&envelope[FILE_MAGIC.len()..ciphertext_start]);
        let mut ciphertext = envelope[ciphertext_start..].to_vec();

        let key_bytes = self.master_key_bytes(false)?;
        let key = cipher_from_key(&key_bytes)?;
        let nonce = Nonce::assume_unique_for_key(nonce_bytes);
        let plaintext = key
            .open_in_place(nonce, Aad::from(FILE_AAD), &mut ciphertext)
            .map_err(|_| {
                "Failed to decrypt credentials: the master key is wrong or the file is corrupted"
                    .to_string()
            })?;
        serde_json::from_slice::<BTreeMap<String, String>>(plaintext)
            .map_err(|_| "Credential store payload is corrupted".to_string())
    }

    fn master_key_bytes(&self, create_if_missing: bool) -> Result<[u8; MASTER_KEY_LEN], String> {
        if let Some(env_key) = &self.env_master_key {
            return decode_env_master_key(env_key);
        }

        let path = self.master_key_path();
        match fs::read(&path) {
            Ok(bytes) => decode_key_file(&path, &bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && create_if_missing => {
                create_master_key_file(&path)?;
                let bytes = fs::read(&path).map_err(|error| {
                    format!(
                        "Failed to read credential master key {}: {error}",
                        path.display()
                    )
                })?;
                decode_key_file(&path, &bytes)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(format!(
                "Credential master key {} is missing; saved credentials cannot be decrypted",
                path.display()
            )),
            Err(error) => Err(format!(
                "Failed to read credential master key {}: {error}",
                path.display()
            )),
        }
    }
}

fn cipher_from_key(key_bytes: &[u8; MASTER_KEY_LEN]) -> Result<LessSafeKey, String> {
    let unbound = UnboundKey::new(&AES_256_GCM, key_bytes)
        .map_err(|_| "Failed to initialize credential cipher".to_string())?;
    Ok(LessSafeKey::new(unbound))
}

fn decode_env_master_key(encoded: &str) -> Result<[u8; MASTER_KEY_LEN], String> {
    let trimmed = encoded.trim();
    let bytes = if trimmed.len() == MASTER_KEY_LEN * 2
        && trimmed.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        hex::decode(trimmed)
            .map_err(|_| "AI_TOOLBOX_MASTER_KEY contains invalid hex".to_string())?
    } else {
        [STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD]
            .into_iter()
            .find_map(|engine| engine.decode(trimmed).ok())
            .ok_or_else(|| {
                "AI_TOOLBOX_MASTER_KEY must encode 32 bytes as 64 hex characters or base64"
                    .to_string()
            })?
    };
    bytes.try_into().map_err(|bytes: Vec<u8>| {
        format!(
            "AI_TOOLBOX_MASTER_KEY must decode to {MASTER_KEY_LEN} bytes, found {}",
            bytes.len()
        )
    })
}

fn decode_key_file(path: &Path, bytes: &[u8]) -> Result<[u8; MASTER_KEY_LEN], String> {
    let len = bytes.len();
    bytes.try_into().map_err(|_| {
        format!(
            "Credential master key {} must be exactly {MASTER_KEY_LEN} bytes, found {len}",
            path.display()
        )
    })
}

fn create_master_key_file(path: &Path) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("Invalid credential master key path {}", path.display()))?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("Failed to create {}: {error}", parent.display()))?;

    let mut key = [0u8; MASTER_KEY_LEN];
    SystemRandom::new()
        .fill(&mut key)
        .map_err(|_| "Failed to generate credential master key".to_string())?;

    let mut suffix = [0u8; 8];
    SystemRandom::new()
        .fill(&mut suffix)
        .map_err(|_| "Failed to generate temporary master key name".to_string())?;
    let temp_path = parent.join(format!(
        ".master-key-{}-{}.tmp",
        std::process::id(),
        hex::encode(suffix)
    ));

    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }

    let write_result = (|| -> std::io::Result<()> {
        let mut file = options.open(&temp_path)?;
        file.write_all(&key)?;
        file.sync_all()?;
        drop(file);
        // hard_link publishes the fully-written file atomically and refuses
        // to replace an existing key, so concurrent processes agree on the
        // first writer's key.
        match fs::hard_link(&temp_path, path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
            Err(error) => Err(error),
        }
    })();
    let _ = fs::remove_file(&temp_path);
    write_result.map_err(|error| {
        format!(
            "Failed to create credential master key {}: {error}",
            path.display()
        )
    })
}

fn write_private_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("Invalid credential store path {}", path.display()))?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("Failed to create {}: {error}", parent.display()))?;

    let mut suffix = [0u8; 8];
    SystemRandom::new()
        .fill(&mut suffix)
        .map_err(|_| "Failed to generate temporary credential file name".to_string())?;
    let temp_path = parent.join(format!(
        ".credentials-{}-{}.tmp",
        std::process::id(),
        hex::encode(suffix)
    ));

    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }

    let write_result = (|| -> std::io::Result<()> {
        let mut file = options.open(&temp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp_path, path)?;
        Ok(())
    })();

    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp_path);
        return Err(format!(
            "Failed to write credential store {}: {error}",
            path.display()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex_key(byte: u8) -> String {
        hex::encode([byte; MASTER_KEY_LEN])
    }

    #[test]
    fn roundtrip_update_delete_and_reopen() {
        let temp = tempfile::tempdir().unwrap();
        let store = FileCredentialStore::with_env_master_key(temp.path(), None);

        assert_eq!(store.get("api_key").unwrap(), None);
        assert!(!store.master_key_path().exists());
        assert!(!store.credentials_path().exists());

        store.set("api_key", "secret-one").unwrap();
        assert_eq!(store.get("api_key").unwrap().as_deref(), Some("secret-one"));
        assert!(store.master_key_path().exists());
        assert_eq!(
            fs::read(store.master_key_path()).unwrap().len(),
            MASTER_KEY_LEN
        );

        let raw_envelope = fs::read(store.credentials_path()).unwrap();
        assert!(!raw_envelope
            .windows(b"secret-one".len())
            .any(|window| window == b"secret-one"));
        assert_eq!(&raw_envelope[..FILE_MAGIC.len()], FILE_MAGIC);

        let key_before = fs::read(store.master_key_path()).unwrap();
        store.set("api_key", "secret-two").unwrap();
        store.set("other", "keep-me").unwrap();
        assert_eq!(store.get("api_key").unwrap().as_deref(), Some("secret-two"));
        assert_eq!(store.get("other").unwrap().as_deref(), Some("keep-me"));
        assert_eq!(fs::read(store.master_key_path()).unwrap(), key_before);

        store.delete("api_key").unwrap();
        store.delete("missing").unwrap();
        assert_eq!(store.get("api_key").unwrap(), None);
        assert_eq!(store.get("other").unwrap().as_deref(), Some("keep-me"));

        let reopened = FileCredentialStore::with_env_master_key(temp.path(), None);
        assert_eq!(reopened.get("api_key").unwrap(), None);
        assert_eq!(reopened.get("other").unwrap().as_deref(), Some("keep-me"));
        assert_eq!(
            reopened.credentials_path(),
            temp.path()
                .join("plugins")
                .join("keys")
                .join("credentials.enc")
        );
    }

    #[test]
    fn env_master_key_takes_priority_and_never_creates_key_file() {
        let temp = tempfile::tempdir().unwrap();
        let env_key = hex_key(0x11);
        let store = FileCredentialStore::with_env_master_key(temp.path(), Some(env_key.clone()));

        store.set("token", "from-env").unwrap();
        store.get("token").unwrap();
        assert!(!store.master_key_path().exists());
        assert_eq!(store.get("token").unwrap().as_deref(), Some("from-env"));

        // A stray master.key file must be ignored while the env key is set.
        create_master_key_file(&store.master_key_path()).unwrap();
        assert!(store.master_key_path().exists());
        assert_eq!(store.get("token").unwrap().as_deref(), Some("from-env"));

        // A different env key cannot decrypt the existing ciphertext.
        let wrong_env = FileCredentialStore::with_env_master_key(temp.path(), Some(hex_key(0x22)));
        assert!(wrong_env.get("token").is_err());

        // Without the env key, the env-encrypted store cannot be read using the
        // unrelated key file, and does not require deleting anything.
        let file_backed = FileCredentialStore::with_env_master_key(temp.path(), None);
        assert!(file_backed.get("token").is_err());
    }

    #[test]
    fn env_master_key_accepts_base64() {
        let temp = tempfile::tempdir().unwrap();
        let raw_key = [0x33u8; MASTER_KEY_LEN];
        let encoded = STANDARD.encode(raw_key);
        let store = FileCredentialStore::with_env_master_key(temp.path(), Some(encoded));

        store.set("secret", "value").unwrap();
        assert_eq!(store.get("secret").unwrap().as_deref(), Some("value"));

        let url_encoded = URL_SAFE_NO_PAD.encode([0x44u8; MASTER_KEY_LEN]);
        let url_store = FileCredentialStore::with_env_master_key(temp.path(), Some(url_encoded));
        assert!(url_store.get("secret").is_err());
    }

    #[test]
    fn missing_master_key_with_existing_ciphertext_fails_without_creating_key() {
        let temp = tempfile::tempdir().unwrap();
        let store = FileCredentialStore::with_env_master_key(temp.path(), None);
        store.set("secret", "value").unwrap();
        fs::remove_file(store.master_key_path()).unwrap();

        let reopened = FileCredentialStore::with_env_master_key(temp.path(), None);
        let error = reopened.get("secret").unwrap_err();
        assert!(error.contains("is missing"));
        assert!(!reopened.master_key_path().exists());
        assert!(reopened.set("other", "value").is_err());
        assert!(!reopened.master_key_path().exists());
    }

    #[test]
    fn invalid_env_key_or_key_file_fails_closed() {
        let temp = tempfile::tempdir().unwrap();

        let invalid_env =
            FileCredentialStore::with_env_master_key(temp.path(), Some("not-a-key".to_string()));
        let error = invalid_env.set("secret", "value").unwrap_err();
        assert!(error.contains("AI_TOOLBOX_MASTER_KEY"));
        assert!(!invalid_env.master_key_path().exists());

        let short_env =
            FileCredentialStore::with_env_master_key(temp.path(), Some(hex::encode([1u8; 16])));
        assert!(short_env.set("secret", "value").is_err());

        let temp2 = tempfile::tempdir().unwrap();
        let store = FileCredentialStore::with_env_master_key(temp2.path(), None);
        store.set("secret", "value").unwrap();
        fs::write(store.master_key_path(), b"too-short").unwrap();
        let error = store.set("other", "value").unwrap_err();
        assert!(error.contains("must be exactly 32 bytes"));
        assert!(store.get("secret").is_err());
    }

    #[test]
    fn corrupted_store_is_detected() {
        let temp = tempfile::tempdir().unwrap();
        let store = FileCredentialStore::with_env_master_key(temp.path(), None);
        store.set("secret", "value").unwrap();
        let path = store.credentials_path();
        let original = fs::read(&path).unwrap();

        let mut tampered = original.clone();
        *tampered.last_mut().unwrap() ^= 0x01;
        fs::write(&path, &tampered).unwrap();
        assert!(store.get("secret").is_err());

        let mut wrong_magic = original.clone();
        wrong_magic[0] ^= 0xff;
        fs::write(&path, &wrong_magic).unwrap();
        assert!(store.get("secret").is_err());

        fs::write(&path, &original[..original.len() - 1]).unwrap();
        assert!(store.get("secret").is_err());

        let mut bad_nonce = original;
        bad_nonce[FILE_MAGIC.len()] ^= 0x80;
        fs::write(&path, &bad_nonce).unwrap();
        assert!(store.get("secret").is_err());
    }

    #[test]
    fn concurrent_sets_do_not_lose_updates() {
        let temp = tempfile::tempdir().unwrap();
        let data_dir = temp.path().to_path_buf();
        let handles: Vec<_> = (0..8)
            .map(|index| {
                let data_dir = data_dir.clone();
                std::thread::spawn(move || {
                    let store = FileCredentialStore::with_env_master_key(data_dir, None);
                    for round in 0..10 {
                        let key = format!("key-{index}-{round}");
                        store.set(&key, "value").unwrap();
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        let store = FileCredentialStore::with_env_master_key(data_dir, None);
        for index in 0..8 {
            for round in 0..10 {
                let key = format!("key-{index}-{round}");
                assert_eq!(store.get(&key).unwrap().as_deref(), Some("value"), "{key}");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn unix_key_and_store_files_are_private() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let store = FileCredentialStore::with_env_master_key(temp.path(), None);
        store.set("secret", "value").unwrap();

        let key_mode = fs::metadata(store.master_key_path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let store_mode = fs::metadata(store.credentials_path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(key_mode, 0o600);
        assert_eq!(store_mode, 0o600);
    }
}
